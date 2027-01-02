//! Offline backup of committed Markdown originals. Never interpret the body.
mod copy;
mod manifest;
mod object_id;
mod postgres;
mod provenance;
mod receipt;
mod source;

use provenance::SourceId;
use std::{env, io};

fn main() -> io::Result<()> {
    let mut args = env::args().skip(1);
    let usage = || io::Error::other("usage: document-archive store|verify [--source-id UUID]");
    let store = match args.next().as_deref() {
        Some("store") => true,
        Some("verify") => false,
        _ => return Err(usage()),
    };
    let source_id = match (args.next().as_deref(), args.next(), args.next()) {
        (None, None, None) => None,
        (Some("--source-id"), Some(value), None) => Some(SourceId::parse(value)?),
        _ => return Err(usage()),
    };
    if env::var_os("PGDATABASE").is_none_or(|s| s.is_empty()) {
        return Err(io::Error::other("set PGDATABASE explicitly"));
    }
    let revision = source::revision()?;
    let tree = source::tree(&revision)?;
    let documents = manifest::documents(&tree, &source::inventory(&revision)?, revision.len())?;
    let count = documents.len();
    let rows = documents
        .iter()
        .map(|doc| source::blob(doc.oid).map(|body| (doc.path, body)));
    postgres::run(&revision, store, source_id.as_ref(), rows)?;
    if source_id.is_some() {
        println!("Source ID matched");
    }
    println!("Verified {count} originals at {revision}");
    Ok(())
}
