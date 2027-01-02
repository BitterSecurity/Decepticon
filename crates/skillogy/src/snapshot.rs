//! Match a committed skill inventory against its stored originals.
mod git;
mod manifest;
mod postgres;

use crate::source_id::SourceId;
use std::io;

pub(super) enum Operation {
    Store,
    Verify,
}

/// Both operations compare every original before returning a verified count.
pub(super) fn run(
    operation: Operation,
    source_id: Option<&SourceId>,
) -> io::Result<(String, usize)> {
    let revision = git::revision()?;
    let tree = git::tree(&revision)?;
    let documents = manifest::documents(&tree, &git::inventory(&revision)?, revision.len())?;
    let count = documents.len();
    let rows = documents
        .iter()
        .map(|doc| git::blob(doc.oid).map(|body| (doc.path, body)));
    postgres::run(&revision, operation, source_id, rows)?;
    Ok((revision, count))
}
