//! Read committed source objects without replacement or lazy network fetches.
use std::{io, process::Command};

fn git(args: &[&str]) -> io::Result<Vec<u8>> {
    let output = Command::new("git")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .args(args)
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other("cannot read committed source"));
    }
    Ok(output.stdout)
}

fn object_id(args: &[&str]) -> io::Result<String> {
    let head = String::from_utf8(git(args)?).map_err(io::Error::other)?;
    let revision = head.trim();
    if !matches!(revision.len(), 40 | 64) || !revision.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::other("invalid object id"));
    }
    Ok(revision.to_owned())
}

pub(super) fn revision() -> io::Result<String> {
    object_id(&["rev-parse", "--verify", "HEAD^{commit}"])
}

pub(super) fn inventory(revision: &str) -> io::Result<Vec<u8>> {
    // Command::output supplies EOF on stdin. No -w: do not write a Git object.
    let empty = object_id(&["hash-object", "-t", "tree", "--stdin"])?;
    git(&[
        "diff-tree",
        "-r",
        "-z",
        "--no-relative",
        "--no-commit-id",
        "--name-only",
        "--no-renames",
        "--ignore-submodules=none",
        &empty,
        revision,
        "--",
    ])
}

pub(super) fn tree(revision: &str) -> io::Result<Vec<u8>> {
    git(&["ls-tree", "-rz", "--full-tree", revision])
}

pub(super) fn blob(oid: &str) -> io::Result<Vec<u8>> {
    git(&["cat-file", "blob", oid])
}
