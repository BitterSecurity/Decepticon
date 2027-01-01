//! Offline backup of committed Markdown originals. Never interpret the body.
use std::env;
use std::io::{self, Write};
use std::process::{Command, Stdio};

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

fn hex(out: &mut impl Write, data: &[u8]) -> io::Result<()> {
    for byte in data {
        write!(out, "{byte:02x}")?;
    }
    Ok(())
}

fn snapshot(out: &mut impl Write, revision: &str, store: bool) -> io::Result<usize> {
    let tree = git(&["ls-tree", "-rz", "--full-tree", revision])?;
    let mut count = 0;
    writeln!(out, "BEGIN; SET LOCAL search_path = pg_catalog;
        CREATE TEMP TABLE source_documents (path text PRIMARY KEY, body text NOT NULL) ON COMMIT DROP;
        COPY pg_temp.source_documents FROM STDIN;")?;
    for entry in tree.split(|b| *b == 0).filter(|s| !s.is_empty()) {
        let mut parts = entry.splitn(2, |b| *b == b'\t');
        let meta = parts.next().unwrap();
        let path = parts
            .next()
            .ok_or_else(|| io::Error::other("invalid tree entry"))?;
        if path != b"SKILL.md" && !path.ends_with(b"/SKILL.md") {
            continue;
        }
        let fields: Vec<_> = meta.split(|b| *b == b' ').collect();
        let [b"100644" | b"100755", b"blob", oid] = fields.as_slice() else {
            return Err(io::Error::other("source must be a regular file"));
        };
        let oid = str::from_utf8(oid).map_err(io::Error::other)?;
        let body = git(&["cat-file", "blob", oid])?;
        hex(out, path)?;
        out.write_all(b"\t")?;
        hex(out, &body)?;
        out.write_all(b"\n")?;
        count += 1;
    }
    if count == 0 {
        return Err(io::Error::other("empty snapshot refused"));
    }
    writeln!(out, "\\.")?;
    if store {
        out.write_all(include_bytes!("store.sql"))?;
    }
    out.write_all(include_bytes!("compare.sql"))?;
    out.flush()?;
    Ok(count)
}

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
    let head = String::from_utf8(git(&["rev-parse", "--verify", "HEAD^{commit}"])?)
        .map_err(io::Error::other)?;
    let revision = head.trim();
    if !matches!(revision.len(), 40 | 64) || !revision.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::other("invalid commit id"));
    }
    let mut child = Command::new("psql")
        .args([
            "-X",
            "-qAt",
            "-w",
            "-v",
            "ON_ERROR_STOP=1",
            "-v",
            &format!("revision={revision}"),
        ])
        .stdout(Stdio::piped())
        // PostgreSQL diagnostics may quote private row values, even on success.
        .stderr(Stdio::null())
        .stdin(Stdio::piped())
        .spawn()?;
    let result = snapshot(
        &mut io::BufWriter::new(child.stdin.take().unwrap()),
        revision,
        store,
    );
    let output = child.wait_with_output()?;
    let count = result?;
    let expected = format!("archive-ok:{revision}:{count}\n");
    if !output.status.success() {
        return Err(io::Error::other("archive transaction failed"));
    }
    if output.stdout != expected.as_bytes() {
        return Err(io::Error::other("archive result unconfirmed"));
    }
    println!("Verified {count} originals at {revision}");
    Ok(())
}
