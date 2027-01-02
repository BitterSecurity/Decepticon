//! Offline backup of committed SKILL.md originals. Never interpret the body.
mod snapshot;
mod source_id;

use snapshot::Operation;
use source_id::SourceId;
use std::{env, io};

fn main() -> io::Result<()> {
    let mut args = env::args().skip(1);
    let usage = || io::Error::other("usage: document-archive store|verify [--source-id UUID]");
    let operation = match args.next().as_deref() {
        Some("store") => Operation::Store,
        Some("verify") => Operation::Verify,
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
    let (revision, count) = snapshot::run(operation, source_id.as_ref())?;
    if source_id.is_some() {
        println!("Source ID matched");
    }
    println!("Verified {count} originals at {revision}");
    Ok(())
}
