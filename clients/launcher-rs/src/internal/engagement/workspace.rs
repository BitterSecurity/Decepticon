//! The engagement directories under `<home>/workspace`.

use std::cmp::Reverse;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use super::lifecycle::is_started;
use super::scope_read::{ScopeSummary, read_scope_summary};
use super::{ASSISTANT_DECEPTICON, Choice, engagement_dir};
use crate::internal::infracontrol::gostd::abs;
use crate::internal::platform::go::{Error, join, quote};

const SLUG_LENGTH: std::ops::RangeInclusive<usize> = 3..=64;

/// One engagement as the picker lists it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EngagementEntry {
    pub slug: String,
    /// The engagement has an enforced machine scope.
    pub ready: bool,
    /// The run has begun, which locks the scope.
    pub started: bool,
    pub scope: ScopeSummary,
    modified: i64,
}

/// Every engagement, the ready ones first and then the latest change first.
pub fn scan_engagements(home: impl AsRef<Path>) -> Result<Vec<EngagementEntry>, Error> {
    let root = join(&[home.as_ref(), Path::new("workspace")]);
    let fail = |error| Error::file("open", &root, &error).wrap("read workspace");
    let listing = match std::fs::read_dir(&root) {
        Ok(listing) => listing,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(fail(error)),
    };
    let mut entries = Vec::new();
    for item in listing {
        let item = item.map_err(fail)?;
        let slug = item.file_name().to_string_lossy().into_owned();
        // Like Go's directory entry, this does not follow symbolic links.
        if item.file_type().is_ok_and(|kind| kind.is_dir()) && !slug.starts_with('.') {
            entries.push(read_entry(&item.path(), slug));
        }
    }
    entries.sort_by(|a, b| a.slug.cmp(&b.slug));
    entries.sort_by_key(|entry| Reverse((entry.ready, entry.modified)));
    Ok(entries)
}

fn read_entry(root: &Path, slug: String) -> EngagementEntry {
    let scope = read_scope_summary(root);
    let info = if scope.enforced {
        std::fs::metadata(root.join("plan").join("roe.json"))
    } else {
        std::fs::symlink_metadata(root)
    };
    EngagementEntry {
        slug,
        ready: scope.enforced,
        started: is_started(root),
        scope,
        modified: info.map_or(0, |info| unix_seconds(&info)),
    }
}

fn unix_seconds(info: &std::fs::Metadata) -> i64 {
    let since = info.modified().map(|time| time.duration_since(UNIX_EPOCH));
    match since {
        Ok(Ok(after)) => i64::try_from(after.as_secs()).unwrap_or(i64::MAX),
        // Rounds down, also before 1970.
        Ok(Err(before)) => {
            let before = before.duration();
            let seconds = i64::try_from(before.as_secs()).unwrap_or(i64::MAX);
            -seconds - i64::from(before.subsec_nanos() > 0)
        }
        Err(_) => 0,
    }
}

/// 3 to 64 lower-case letters, digits and internal hyphens.
pub(super) fn is_slug(name: &str) -> bool {
    let known = |c: u8| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'-');
    SLUG_LENGTH.contains(&name.len())
        && name.bytes().all(known)
        && !name.starts_with('-')
        && !name.ends_with('-')
}

/// Whether `slug` can name a new engagement.
pub(super) fn validate_slug(home: &Path, slug: &str) -> Result<(), Error> {
    if !is_slug(slug) {
        return Err(Error::new(format!(
            "engagement name must be 3-64 chars, lowercase letters / digits / internal hyphens (got {})",
            quote(slug)
        )));
    }
    if scan_engagements(home)?
        .iter()
        .any(|entry| entry.slug == slug)
    {
        return Err(Error::new(format!(
            "engagement {} already exists — pick a different name or resume it",
            quote(slug)
        )));
    }
    Ok(())
}

pub fn resolve_existing(home: impl AsRef<Path>, slug: &str) -> Result<Choice, Error> {
    resolve_existing_at(home, slug, "")
}

/// The choice for an engagement that exists. `document_root`, when not empty, is
/// the desktop's document directory and must lie two levels below `home`, with
/// neither level a symbolic link.
pub fn resolve_existing_at(
    home: impl AsRef<Path>,
    slug: &str,
    document_root: impl AsRef<Path>,
) -> Result<Choice, Error> {
    let (home, document_root) = (home.as_ref(), document_root.as_ref());
    if !is_slug(slug) {
        let name = quote(slug);
        return Err(Error::new(format!("invalid engagement name {name}")));
    }
    let dir = if document_root.as_os_str().is_empty() {
        engagement_dir(home, slug)
    } else {
        document_directory(home, document_root)?
    };
    if !is_real_directory(&dir).map_err(|error| error.wrap("inspect engagement"))? {
        let name = quote(slug);
        let message = format!("engagement {name} is not a regular directory");
        return Err(Error::new(message));
    }
    Ok(choice_at(slug, dir))
}

fn document_directory(home: &Path, document_root: &Path) -> Result<PathBuf, Error> {
    let absolute = |path: &Path| abs(path).map_err(|error| Error::file("getwd", path, &error));
    let (home, root) = (absolute(home)?, absolute(document_root)?);
    let below = components_below(&home, &root);
    let [Component::Normal(first), Component::Normal(_)] = below[..] else {
        return Err(Error::new(
            "desktop engagement documents must belong to this Local home",
        ));
    };
    for parent in [&home, &home.join(first)] {
        if !is_real_directory(parent)? {
            return Err(Error::new(
                "desktop document parent is not a regular directory",
            ));
        }
    }
    Ok(root)
}

/// The components of `path` after `base`, or none if it is not below it. Windows
/// names are compared without case.
fn components_below<'a>(base: &Path, path: &'a Path) -> Vec<Component<'a>> {
    let mut rest = path.components();
    let same = |a: Component<'_>, b: Component<'_>| {
        let (a, b) = (a.as_os_str(), b.as_os_str());
        a == b || (cfg!(windows) && a.eq_ignore_ascii_case(b))
    };
    let below = base
        .components()
        .all(|part| rest.next().is_some_and(|found| same(part, found)));
    if below { rest.collect() } else { Vec::new() }
}

/// A directory itself, not a symbolic link to one.
fn is_real_directory(path: &Path) -> Result<bool, Error> {
    let info =
        std::fs::symlink_metadata(path).map_err(|error| Error::file("lstat", path, &error))?;
    Ok(info.is_dir())
}

pub(super) fn choice_for_engagement(home: &Path, slug: &str) -> Choice {
    choice_at(slug, engagement_dir(home, slug))
}

fn choice_at(slug: &str, workspace: PathBuf) -> Choice {
    let summary = read_scope_summary(&workspace);
    Choice {
        assistant_id: ASSISTANT_DECEPTICON.to_owned(),
        engagement: slug.to_owned(),
        workspace_path: workspace,
        mode: "red".to_owned(),
        authorization_confirmed: summary.enforced && !summary.target.is_empty(),
        target: summary.target,
    }
}
