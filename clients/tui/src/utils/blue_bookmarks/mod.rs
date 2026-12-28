//! Private incident bookmarks, stored as immutable revision snapshots.

#[cfg(unix)]
mod store;

use std::path::PathBuf;

use indexmap::IndexSet;
use serde_json::{Value, json};

use super::{sha256_hex, state_dir};
use crate::error::{Error, Result};
use crate::host::Host;
use crate::{js, paths};

#[cfg(unix)]
const MAX_BOOKMARKS: usize = 100;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BookmarkScope {
    pub key: String,
    pub path: PathBuf,
}

/// Incident IDs that are safe to store and show.
pub fn is_blue_incident_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.:-".contains(&byte))
}

/// Bookmark location for this engagement and workspace; `None` without one.
pub fn blue_bookmark_scope(host: &Host) -> Option<BookmarkScope> {
    let env = &host.env;
    let engagement = env.text("DECEPTICON_ENGAGEMENT");
    let engagement = js::trim(&engagement);
    if engagement.is_empty() {
        return None;
    }
    let workspace = env
        .non_empty("DECEPTICON_WORKSPACE_PATH")
        .unwrap_or_else(|| host.runtime_workspace());
    let blue = env.text("DECEPTICON_BLUE_WORKSPACE");
    let blue = Some(js::trim(&blue))
        .filter(|path| !path.is_empty())
        .map(resolved);
    let identity = json!([engagement, resolved(&workspace), blue]);
    let key = sha256_hex(js::stringify(&identity).as_bytes());
    let path = paths::normalize(&state_dir(env).join("blue-bookmarks").join(&key));
    Some(BookmarkScope { key, path })
}

fn resolved(path: &str) -> Value {
    paths::text(&paths::absolute(path)).into()
}

/// The account that must own bookmark files, where that can be determined.
fn owner() -> Option<u32> {
    #[cfg(unix)]
    return Some(rustix::process::getuid().as_raw());
    #[cfg(not(unix))]
    None
}

fn require_owner(owner: Option<u32>) -> Result<u32> {
    owner.ok_or_else(|| {
        Error::new("Blue bookmarks are unavailable: private ownership cannot be verified on this platform.")
    })
}

pub fn read_blue_bookmarks(scope: &BookmarkScope) -> Result<IndexSet<String>> {
    read_as(scope, owner())
}

pub fn set_blue_bookmark(scope: &BookmarkScope, id: &str, saved: bool) -> Result<()> {
    set_as(scope, id, saved, owner())
}

#[cfg(unix)]
fn read_as(scope: &BookmarkScope, owner: Option<u32>) -> Result<IndexSet<String>> {
    Ok(store::read(scope, require_owner(owner)?)?.ids)
}

#[cfg(unix)]
fn set_as(scope: &BookmarkScope, id: &str, saved: bool, owner: Option<u32>) -> Result<()> {
    let owner = require_owner(owner)?;
    match store::stage(scope, id, saved, owner)? {
        Some(staged) => staged.publish(),
        None => Ok(()),
    }
}

#[cfg(not(unix))]
fn read_as(_: &BookmarkScope, owner: Option<u32>) -> Result<IndexSet<String>> {
    require_owner(owner).map(|_| IndexSet::new())
}

#[cfg(not(unix))]
fn set_as(_: &BookmarkScope, _: &str, _: bool, owner: Option<u32>) -> Result<()> {
    require_owner(owner).map(drop)
}

#[cfg(test)]
mod tests;
