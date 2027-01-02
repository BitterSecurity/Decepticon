//! Read committed source objects without replacement or lazy network fetches.
use crate::object_id;
use std::{
    io::{self, Write},
    process::{Command, Stdio},
};

fn command() -> Command {
    let mut command = Command::new("git");
    command
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1");
    command
}

fn git(args: &[&str]) -> io::Result<Vec<u8>> {
    let output = command().args(args).output()?;
    if !output.status.success() {
        return Err(io::Error::other("cannot read committed source"));
    }
    Ok(output.stdout)
}

pub(super) fn revision() -> io::Result<String> {
    let response = git(&[
        "rev-parse",
        "--show-object-format=output",
        "--verify",
        "HEAD^{commit}",
    ])?;
    object_id::revision(&response).map(str::to_owned)
}

pub(super) fn inventory(revision: &str) -> io::Result<Vec<u8>> {
    // Command::output supplies EOF on stdin. No -w: do not write a Git object.
    let response = git(&["hash-object", "-t", "tree", "--stdin"])?;
    let empty = object_id::parse(&response, revision.len())?;
    git(&[
        "diff-tree",
        "-r",
        "-z",
        "--no-relative",
        "--no-commit-id",
        "--raw",
        "--no-abbrev",
        "--no-renames",
        "--ignore-submodules=none",
        empty,
        revision,
        "--",
    ])
}

pub(super) fn tree(revision: &str) -> io::Result<Vec<u8>> {
    git(&["ls-tree", "-rz", "--full-tree", revision])
}

pub(super) fn blob(oid: &str) -> io::Result<Vec<u8>> {
    let body = git(&["cat-file", "blob", oid])?;
    // Check the exact bytes read, including empty blobs. No -w or path filters.
    let mut child = command()
        .args(["hash-object", "--stdin", "--no-filters"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let sent = child.stdin.take().unwrap().write_all(&body);
    let output = child.wait_with_output()?;
    sent?;
    if !output.status.success() || output.stdout.strip_suffix(b"\n") != Some(oid.as_bytes()) {
        return Err(io::Error::other("source blob mismatch"));
    }
    Ok(body)
}
