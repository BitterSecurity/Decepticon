//! Bounded, noninteractive Git fetches for the local reference cache.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use uuid::Uuid;

use super::{catalog, default_cache_root};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Source<'a> {
    pub slug: &'a str,
    pub url: &'a str,
}

pub const INDEXED_SOURCES: [Source<'static>; 7] = [
    Source {
        slug: "payloads-all-the-things",
        url: "https://github.com/swisskyrepo/PayloadsAllTheThings",
    },
    Source {
        slug: "trickest-cve",
        url: "https://github.com/trickest/cve",
    },
    Source {
        slug: "penetration-testing-poc",
        url: "https://github.com/Mr-xn/Penetration_Testing_POC",
    },
    Source {
        slug: "hackerone-reports",
        url: "https://github.com/reddelexc/hackerone-reports",
    },
    Source {
        slug: "book-of-secret-knowledge",
        url: "https://github.com/trimstray/the-book-of-secret-knowledge",
    },
    Source {
        slug: "redteam-tools",
        url: "https://github.com/A-poc/RedTeam-Tools",
    },
    Source {
        slug: "all-about-bug-bounty",
        url: "https://github.com/daffainfo/AllAboutBugBounty",
    },
];

pub fn source(slug: &str) -> Option<Source<'static>> {
    INDEXED_SOURCES
        .iter()
        .copied()
        .find(|entry| entry.slug == slug)
}

pub fn selected_cache_root(root: Option<&Path>) -> Result<PathBuf, String> {
    let selected = root
        .map(Path::to_path_buf)
        .or_else(default_cache_root)
        .ok_or_else(|| "HOME or DECEPTICON_REFERENCES_ROOT must be set".to_owned())?;
    if selected.exists() {
        return selected
            .canonicalize()
            .map_err(|error| format!("cannot resolve reference root: {error}"));
    }
    if selected.is_absolute() {
        Ok(selected)
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(selected))
            .map_err(|error| format!("cannot resolve reference root: {error}"))
    }
}

pub fn cache_root(root: Option<&Path>) -> Result<PathBuf, String> {
    let selected = selected_cache_root(root)?;
    fs::create_dir_all(&selected)
        .map_err(|error| format!("cannot create reference root: {error}"))?;
    selected
        .canonicalize()
        .map_err(|error| format!("cannot resolve reference root: {error}"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FetchStatus {
    pub size_bytes: u64,
}

pub struct Git {
    executable: PathBuf,
}

impl Default for Git {
    fn default() -> Self {
        Self {
            executable: PathBuf::from("git"),
        }
    }
}

impl Git {
    #[cfg(all(test, unix))]
    pub(crate) fn at(executable: PathBuf) -> Self {
        Self { executable }
    }

    fn run(
        &self,
        args: &[OsString],
        timeout: Duration,
        capture_stdout: bool,
    ) -> Result<String, String> {
        let mut command = Command::new(&self.executable);
        command.args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "credential.helper=",
        ]);
        command.args(args);
        command.stdin(Stdio::null()).stderr(Stdio::inherit());
        command.stdout(if capture_stdout {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("GIT_") {
                command.env_remove(key);
            }
        }
        command
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ALLOW_PROTOCOL", "https:http")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_COUNT", "0")
            .env("GIT_ASKPASS", "/bin/true");
        let mut child = command
            .spawn()
            .map_err(|error| format!("cannot start git: {error}"))?;
        let deadline = Instant::now() + timeout;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    if !status.success() {
                        return Err(format!("git exited with {status}"));
                    }
                    if capture_stdout {
                        use std::io::Read;
                        let mut output = Vec::new();
                        if let Some(stdout) = child.stdout.take() {
                            stdout
                                .take(16 * 1024)
                                .read_to_end(&mut output)
                                .map_err(|error| format!("cannot read git output: {error}"))?;
                        }
                        return Ok(String::from_utf8_lossy(&output).trim().to_owned());
                    }
                    return Ok(String::new());
                }
                Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(25)),
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("git timed out after {} seconds", timeout.as_secs()));
                }
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("cannot wait for git: {error}"));
                }
            }
        }
    }

    pub fn ensure_cached(&self, root: &Path, entry: Source<'_>) -> Result<FetchStatus, String> {
        if !catalog::get(entry.slug)
            .is_some_and(|known| known.fetch_hint == "git" && known.url == entry.url)
        {
            return Err("reference source is not a catalogued Git repository".into());
        }
        let destination = root.join(entry.slug);
        match fs::symlink_metadata(&destination) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err("reference checkout is a symlink".into());
            }
            Ok(metadata) if !metadata.is_dir() => {
                return Err("reference checkout is not a directory".into());
            }
            Ok(_) => {
                let git_dir = destination.join(".git");
                let metadata = fs::symlink_metadata(&git_dir)
                    .map_err(|_| "existing reference checkout has no .git directory".to_owned())?;
                if !metadata.is_dir() || metadata.file_type().is_symlink() {
                    return Err("existing reference checkout has unsafe .git metadata".into());
                }
                if has_symlink(&git_dir)? {
                    return Err("existing reference .git metadata contains a symlink".into());
                }
                let remote = self.run(
                    &[
                        "-C".into(),
                        destination.clone().into_os_string(),
                        "config".into(),
                        "--get".into(),
                        "remote.origin.url".into(),
                    ],
                    Duration::from_secs(10),
                    true,
                )?;
                if remote != entry.url {
                    return Err("reference remote URL mismatch".into());
                }
                let staging = root.join(format!(".{}-hydrate-{}", entry.slug, Uuid::new_v4()));
                if let Err(error) = super::generation::copy_checkout(&destination, &staging) {
                    let _ = fs::remove_dir_all(&staging);
                    return Err(error);
                }
                let mut worktree = OsString::from("core.worktree=");
                worktree.push(&staging);
                let pulled = self.run(
                    &[
                        "-c".into(),
                        worktree,
                        "-C".into(),
                        staging.clone().into_os_string(),
                        "pull".into(),
                        "--ff-only".into(),
                        "origin".into(),
                        "HEAD".into(),
                    ],
                    Duration::from_secs(120),
                    false,
                );
                if let Err(error) = pulled {
                    let _ = fs::remove_dir_all(&staging);
                    return Err(error);
                }
                if !fs::symlink_metadata(&staging)
                    .is_ok_and(|metadata| metadata.is_dir() && !metadata.file_type().is_symlink())
                    || !staging
                        .canonicalize()
                        .is_ok_and(|resolved| resolved.starts_with(root))
                    || !fs::symlink_metadata(staging.join(".git")).is_ok_and(|metadata| {
                        metadata.is_dir() && !metadata.file_type().is_symlink()
                    })
                    || has_symlink(&staging.join(".git")).unwrap_or(true)
                {
                    let _ = fs::remove_dir_all(&staging);
                    return Err("updated reference checkout is unsafe".into());
                }
                if let Err(error) = super::generation::swap_published(root, entry.slug, &staging) {
                    let _ = fs::remove_dir_all(&staging);
                    return Err(error);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let staging = root.join(format!(".{}-hydrate-{}", entry.slug, Uuid::new_v4()));
                let cloned = self.run(
                    &[
                        "clone".into(),
                        "--quiet".into(),
                        "--depth".into(),
                        "1".into(),
                        "--".into(),
                        entry.url.into(),
                        staging.clone().into_os_string(),
                    ],
                    Duration::from_secs(300),
                    false,
                );
                if let Err(error) = cloned {
                    let _ = fs::remove_dir_all(&staging);
                    return Err(error);
                }
                if !fs::symlink_metadata(&staging)
                    .is_ok_and(|metadata| metadata.is_dir() && !metadata.file_type().is_symlink())
                    || !staging
                        .canonicalize()
                        .is_ok_and(|resolved| resolved.starts_with(root))
                    || !fs::symlink_metadata(staging.join(".git")).is_ok_and(|metadata| {
                        metadata.is_dir() && !metadata.file_type().is_symlink()
                    })
                    || has_symlink(&staging.join(".git")).unwrap_or(true)
                {
                    let _ = fs::remove_dir_all(&staging);
                    return Err("clone did not produce a .git directory".into());
                }
                if fs::symlink_metadata(&destination).is_ok() {
                    let _ = fs::remove_dir_all(&staging);
                    return Err("reference checkout appeared during clone".into());
                }
                if let Err(error) = super::generation::swap_published(root, entry.slug, &staging) {
                    let _ = fs::remove_dir_all(&staging);
                    return Err(error);
                }
            }
            Err(error) => return Err(format!("cannot inspect reference checkout: {error}")),
        }
        let resolved = destination
            .canonicalize()
            .map_err(|error| format!("cannot resolve reference checkout: {error}"))?;
        if !resolved.starts_with(root) {
            return Err("reference checkout escaped cache root".into());
        }
        Ok(FetchStatus {
            size_bytes: dir_size(&resolved)?,
        })
    }
}

fn dir_size(root: &Path) -> Result<u64, String> {
    let mut total = 0_u64;
    let mut directories = vec![root.to_path_buf()];
    while let Some(directory) = directories.pop() {
        for entry in
            fs::read_dir(directory).map_err(|error| format!("cannot size reference: {error}"))?
        {
            let entry = entry.map_err(|error| format!("cannot size reference: {error}"))?;
            let metadata = fs::symlink_metadata(entry.path())
                .map_err(|error| format!("cannot size reference: {error}"))?;
            if metadata.is_dir() {
                directories.push(entry.path());
            } else if metadata.is_file() {
                total = total.saturating_add(metadata.len());
            }
        }
    }
    Ok(total)
}

fn has_symlink(root: &Path) -> Result<bool, String> {
    let mut directories = vec![root.to_path_buf()];
    while let Some(directory) = directories.pop() {
        for entry in
            fs::read_dir(directory).map_err(|error| format!("cannot inspect .git: {error}"))?
        {
            let entry = entry.map_err(|error| format!("cannot inspect .git: {error}"))?;
            let metadata = fs::symlink_metadata(entry.path())
                .map_err(|error| format!("cannot inspect .git: {error}"))?;
            if metadata.file_type().is_symlink() {
                return Ok(true);
            }
            if metadata.is_dir() {
                directories.push(entry.path());
            }
        }
    }
    Ok(false)
}

pub fn cached_size(root: &Path, entry: Source<'_>) -> Option<u64> {
    let path = root.join(entry.slug);
    let metadata = fs::symlink_metadata(&path).ok()?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return None;
    }
    let resolved = path.canonicalize().ok()?;
    if !resolved.starts_with(root) {
        return None;
    }
    dir_size(&resolved).ok()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn read_only_root_selection_does_not_create_a_cache() {
        let parent = tempfile::tempdir().unwrap();
        let absent = parent.path().join("not-yet-hydrated");
        assert_eq!(selected_cache_root(Some(&absent)).unwrap(), absent);
        assert!(!absent.exists());
    }

    #[test]
    fn git_runner_refuses_sources_outside_the_fixed_catalog() {
        let root = tempfile::tempdir().unwrap();
        let git = Git::at(root.path().join("not-a-git-binary"));
        let source = Source {
            slug: "../../outside",
            url: "https://github.com/trickest/cve",
        };
        assert!(git.ensure_cached(root.path(), source).is_err());
        assert!(!root.path().join("outside").exists());
        let changed_url = Source {
            slug: "trickest-cve",
            url: "https://example.test/other",
        };
        assert!(git.ensure_cached(root.path(), changed_url).is_err());
    }

    #[test]
    fn timed_out_git_is_killed_and_reported() {
        let root = tempfile::tempdir().unwrap();
        let script = root.path().join("slow-git");
        fs::write(&script, "#!/bin/sh\nexec sleep 5\n").unwrap();
        let mut permissions = fs::metadata(&script).unwrap().permissions();
        permissions.set_mode(0o700);
        fs::set_permissions(&script, permissions).unwrap();
        let git = Git::at(script);
        let started = Instant::now();
        let error = git
            .run(&["version".into()], Duration::from_millis(50), false)
            .unwrap_err();
        assert!(error.contains("timed out"));
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
