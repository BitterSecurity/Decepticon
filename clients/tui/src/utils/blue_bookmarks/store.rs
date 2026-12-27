//! Snapshot files: every update claims the next revision name with a hard
//! link, so a concurrent writer fails instead of overwriting.

use std::fs::{File, Metadata, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use indexmap::IndexSet;
use serde_json::{Value, json};

use super::{BookmarkScope, MAX_BOOKMARKS, is_blue_incident_id};
use crate::error::{Error, Result};
use crate::{js, paths};

const MAX_FILE_BYTES: u64 = 32_768;
const MAX_REVISION: u64 = 9_007_199_254_740_991;

#[derive(Debug, Default)]
pub struct Snapshot {
    revision: u64,
    pub ids: IndexSet<String>,
}

fn owner_private(stat: &Metadata, owner: u32) -> bool {
    stat.uid() == owner && stat.mode() & 0o077 == 0
}

fn entry(path: &Path) -> Result<Option<Metadata>> {
    match std::fs::symlink_metadata(path) {
        Ok(stat) => Ok(Some(stat)),
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            Ok(None)
        }
        Err(error) => Err(Error::io(&error, "lstat", &paths::text(path))),
    }
}

/// Whether the directory exists; one others can access is refused.
fn private_directory(path: &Path, owner: u32) -> Result<bool> {
    let Some(stat) = entry(path)? else {
        return Ok(false);
    };
    if stat.is_dir() && owner_private(&stat, owner) {
        return Ok(true);
    }
    Err(Error::new("Blue bookmark directory is not private."))
}

fn names(path: &Path) -> std::io::Result<Vec<String>> {
    std::fs::read_dir(path)?
        .map(|item| Ok(item?.file_name().to_string_lossy().into_owned()))
        .collect()
}

fn is_staging_name(name: &str) -> bool {
    name.strip_prefix('.')
        .and_then(|name| name.strip_suffix(".tmp"))
        .is_some_and(|id| {
            id.len() == 36
                && id
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f' | b'-'))
        })
}

fn snapshot_revision(name: &str) -> Option<u64> {
    let digits = name.strip_suffix(".json")?;
    (digits.len() == 16 && digits.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| digits.parse().ok())?
}

/// A published snapshot can keep its staging name while the writer is running
/// or after it was interrupted. Any other hard link is refused.
fn has_staging_alias(scope: &BookmarkScope, opened: &Metadata) -> Option<bool> {
    for name in names(&scope.path).ok()? {
        if is_staging_name(&name)
            && let Some(alias) = entry(&scope.path.join(name)).ok()?
            && alias.is_file()
            && (alias.dev(), alias.ino()) == (opened.dev(), opened.ino())
        {
            return Some(true);
        }
    }
    Some(false)
}

fn acceptable_links(scope: &BookmarkScope, file: &File, opened: &Metadata) -> Option<bool> {
    Some(match opened.nlink() {
        1 => true,
        2 => has_staging_alias(scope, opened)? || file.metadata().ok()?.nlink() == 1,
        _ => false,
    })
}

/// The IDs of one snapshot; `None` if it is damaged, unsafe or foreign.
fn read_ids(
    scope: &BookmarkScope,
    path: &Path,
    revision: u64,
    owner: u32,
) -> Option<IndexSet<String>> {
    let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(flags.bits() as i32)
        .open(path)
        .ok()?;
    let opened = file.metadata().ok()?;
    let safe = opened.is_file() && owner_private(&opened, owner) && opened.size() <= MAX_FILE_BYTES;
    if !safe || !acceptable_links(scope, &file, &opened)? {
        return None;
    }
    let mut bytes = Vec::new();
    (&file)
        .take(opened.size() + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    let after = file.metadata().ok()?;
    let unlinked = opened.nlink() == 2 && after.nlink() == 1;
    let times = |stat: &Metadata| {
        (
            (stat.mtime(), stat.mtime_nsec()),
            (stat.ctime(), stat.ctime_nsec()),
        )
    };
    let unchanged = bytes.len() as u64 == opened.size()
        && after.size() == opened.size()
        && times(&after).0 == times(&opened).0
        && owner_private(&after, owner)
        && (times(&after).1 == times(&opened).1 || unlinked);
    if !unchanged {
        return None;
    }
    parse(
        &js::parse(&String::from_utf8_lossy(&bytes)).ok()?,
        scope,
        revision,
    )
}

fn parse(value: &Value, scope: &BookmarkScope, revision: u64) -> Option<IndexSet<String>> {
    let fields = value.as_object()?;
    let valid = fields.len() == 4
        && fields.get("version")? == 1
        && fields.get("revision")?.as_u64()? == revision
        && fields.get("scope")? == scope.key.as_str();
    let stored = fields.get("ids")?.as_array()?;
    let ids: IndexSet<String> = stored
        .iter()
        .map(|id| {
            id.as_str()
                .filter(|id| is_blue_incident_id(id))
                .map(String::from)
        })
        .collect::<Option<_>>()?;
    (valid && stored.len() <= MAX_BOOKMARKS && ids.len() == stored.len()).then_some(ids)
}

fn read_latest(scope: &BookmarkScope, owner: u32) -> Option<Snapshot> {
    let directory = scope.path.parent()?;
    if !private_directory(directory, owner).ok()? || !private_directory(&scope.path, owner).ok()? {
        return Some(Snapshot::default());
    }
    let mut latest: Option<(u64, String)> = None;
    for name in names(&scope.path).ok()? {
        let Some(revision) = snapshot_revision(&name) else {
            continue;
        };
        if !(1..=MAX_REVISION).contains(&revision) {
            return None;
        }
        if latest.as_ref().is_none_or(|(newest, _)| revision > *newest) {
            latest = Some((revision, name));
        }
    }
    let Some((revision, name)) = latest else {
        return Some(Snapshot::default());
    };
    let ids = read_ids(scope, &scope.path.join(name), revision, owner)?;
    Some(Snapshot { revision, ids })
}

pub fn read(scope: &BookmarkScope, owner: u32) -> Result<Snapshot> {
    read_latest(scope, owner).ok_or_else(|| {
        Error::new("Blue bookmark file is damaged, unsafe, or belongs to another workspace; it was not changed.")
    })
}

/// A complete snapshot under its private staging name.
#[derive(Debug)]
pub struct Staged {
    temporary: PathBuf,
    pub destination: PathBuf,
}

/// Write the next snapshot without publishing it; `None` if nothing changes.
pub fn stage(scope: &BookmarkScope, id: &str, saved: bool, owner: u32) -> Result<Option<Staged>> {
    if !is_blue_incident_id(id) {
        return Err(Error::new("Invalid Blue incident ID."));
    }
    let Snapshot { revision, mut ids } = read(scope, owner)?;
    if ids.contains(id) == saved {
        return Ok(None);
    }
    if saved && ids.len() == MAX_BOOKMARKS {
        return Err(Error::new(format!(
            "Bookmark limit reached ({MAX_BOOKMARKS}); remove one first."
        )));
    }
    if revision == MAX_REVISION {
        return Err(Error::new("Blue bookmark revision limit reached."));
    }
    if saved {
        ids.insert(id.into());
    } else {
        ids.shift_remove(id);
    }
    for directory in [scope.path.parent().unwrap_or(&scope.path), &scope.path] {
        super::super::export_session::create_private_directory(directory)?;
        if !private_directory(directory, owner)? {
            return Err(Error::new("Blue bookmark directory is missing."));
        }
    }
    let next = revision + 1;
    let contents =
        json!({ "version": 1, "revision": next, "scope": scope.key, "ids": ids }).to_string();
    Staged::write(scope, next, &contents).map(Some)
}

impl Staged {
    fn write(scope: &BookmarkScope, revision: u64, contents: &str) -> Result<Self> {
        let temporary = scope.path.join(format!(".{}.tmp", uuid::Uuid::new_v4()));
        let name = paths::text(&temporary);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)
            .map_err(|error| Error::io(&error, "open", &name))?;
        let staged = Self {
            temporary,
            destination: scope.path.join(format!("{revision:016}.json")),
        };
        let written = file
            .write_all(contents.as_bytes())
            .map_err(|error| Error::io(&error, "write", ""));
        match written {
            Ok(()) => Ok(staged),
            Err(error) => staged.discard().and(Err(error)),
        }
    }

    /// Claim the revision name, or fail without replacing any entry.
    pub fn publish(self) -> Result<()> {
        let linked = std::fs::hard_link(&self.temporary, &self.destination).map_err(|error| {
            if error.kind() == ErrorKind::AlreadyExists {
                return Error::new(
                    "Blue bookmark store changed; this update was not applied. Retry the command.",
                );
            }
            let names = [&self.temporary, &self.destination].map(|path| paths::text(path));
            Error::io(&error, "link", &names.join("' -> '"))
        });
        self.discard().and(linked)
    }

    fn discard(self) -> Result<()> {
        std::fs::remove_file(&self.temporary)
            .map_err(|error| Error::io(&error, "unlink", &paths::text(&self.temporary)))
    }

    /// Publish and stop before removing the staging name, as a killed writer.
    #[cfg(test)]
    pub fn publish_and_crash(&self) {
        std::fs::hard_link(&self.temporary, &self.destination).expect("link");
    }
}
