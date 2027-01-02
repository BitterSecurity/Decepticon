//! Offline backup of committed SKILL.md originals. Never interpret the body.
mod snapshot;
mod source_id;

use snapshot::Operation;
use source_id::SourceId;
use std::{env, io};

fn main() -> io::Result<()> {
    let mut args = env::args().skip(1);
    let usage = || {
        io::Error::other(
            "usage: document-archive store|verify [--source-id UUID] or record-copy|verify-copy --source-id UUID --copy-id UUID",
        )
    };
    let action = args.next();
    let source_id = match args.next().as_deref() {
        None => None,
        Some("--source-id") => Some(SourceId::parse(args.next().ok_or_else(usage)?)?),
        _ => return Err(usage()),
    };
    let operation = match action.as_deref() {
        Some("store") => Operation::Store,
        Some("verify") => Operation::Verify,
        Some(action @ ("record-copy" | "verify-copy")) => {
            let source = source_id.as_ref().ok_or_else(usage)?;
            if args.next().as_deref() != Some("--copy-id") {
                return Err(usage());
            }
            let copy = SourceId::parse(args.next().ok_or_else(usage)?)?;
            if source.as_str() == copy.as_str() {
                return Err(io::Error::other("copy and source IDs must differ"));
            }
            if action == "record-copy" {
                Operation::RecordCopy(copy)
            } else {
                Operation::VerifyCopy(copy)
            }
        }
        _ => return Err(usage()),
    };
    if args.next().is_some() {
        return Err(usage());
    }
    if env::var_os("PGDATABASE").is_none_or(|s| s.is_empty()) {
        return Err(io::Error::other("set PGDATABASE explicitly"));
    }
    let (revision, count) = snapshot::run(&operation, source_id.as_ref())?;
    if source_id.is_some() {
        println!("Source ID matched");
    }
    if operation.copy_id().is_some() {
        println!("Copy ID matched");
    }
    println!("Verified {count} originals at {revision}");
    Ok(())
}
