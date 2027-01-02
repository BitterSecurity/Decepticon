//! Path-based inference of whether a `SKILL.md` describes an offensive skill.
//!
//! Parity port of `decepticon.skill_audit.path_kind`: anything under
//! `/skills/<source>/reporting/` or `/skills/<source>/analyst/` is non-offensive;
//! everything else is offensive.

use std::sync::LazyLock;

use regex::Regex;

static NON_OFFENSIVE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|/)skills/[^/]+(?:/[^/]+)*/(?:reporting|analyst)/")
        .expect("static non-offensive skill path regex must compile")
});

/// Return `true` if the `SKILL.md` path indicates an offensive skill.
pub fn is_offensive_path(path: &str) -> bool {
    let normalized = path.replace('\\', "/");
    !NON_OFFENSIVE_RE.is_match(&normalized)
}
