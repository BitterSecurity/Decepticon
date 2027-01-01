//! Offline backup of committed Markdown originals. Never interpret the body.
mod manifest;
mod postgres;
mod receipt;
mod source;

use std::{env, io};

fn main() -> io::Result<()> {
    let mut args = env::args().skip(1);
    let store = match (args.next().as_deref(), args.next()) {
        (Some("store"), None) => true,
        (Some("verify"), None) => false,
        _ => return Err(io::Error::other("usage: document-archive store|verify")),
    };
    if env::var_os("PGDATABASE").is_none_or(|s| s.is_empty()) {
        return Err(io::Error::other("set PGDATABASE explicitly"));
    }
    let revision = source::revision()?;
    let count = postgres::run(&revision, store)?;
    println!("Verified {count} originals at {revision}");
    Ok(())
}
