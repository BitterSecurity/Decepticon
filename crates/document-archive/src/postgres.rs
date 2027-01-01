//! Stage the snapshot and require a post-commit response.
use crate::{receipt, source};
use std::io::{self, Write};
use std::process::{Command, Stdio};

fn hex(out: &mut impl Write, data: &[u8]) -> io::Result<()> {
    for byte in data {
        write!(out, "{byte:02x}")?;
    }
    Ok(())
}

fn snapshot(out: &mut impl Write, revision: &str, store: bool) -> io::Result<usize> {
    let tree = source::tree(revision)?;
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
        let body = source::blob(oid)?;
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

pub(super) fn run(revision: &str, store: bool) -> io::Result<usize> {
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
    receipt::verify(output.status.success(), &output.stdout, revision, count)?;
    Ok(count)
}
