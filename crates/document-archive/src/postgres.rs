//! Stage the snapshot and require a post-commit response.
use crate::{manifest, provenance::SourceId, receipt, source};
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
    let documents = manifest::documents(&tree, &source::inventory(revision)?, revision.len())?;
    writeln!(out, "BEGIN; SET LOCAL search_path = pg_catalog;
        CREATE TEMP TABLE source_documents (path text PRIMARY KEY, body text NOT NULL) ON COMMIT DROP;
        COPY pg_temp.source_documents FROM STDIN;")?;
    for document in &documents {
        let body = source::blob(document.oid)?;
        hex(out, document.path)?;
        out.write_all(b"\t")?;
        hex(out, &body)?;
        out.write_all(b"\n")?;
    }
    writeln!(out, "\\.")?;
    if store {
        out.write_all(include_bytes!("store.sql"))?;
    }
    out.write_all(include_bytes!("compare.sql"))?;
    out.flush()?;
    Ok(documents.len())
}

pub(super) fn run(revision: &str, store: bool, source_id: Option<&SourceId>) -> io::Result<usize> {
    let mut command = Command::new("psql");
    if let Some(id) = source_id {
        command.args(["-v", &format!("source_id={}", id.as_str())]);
    }
    let mut child = command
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
    receipt::verify(
        output.status.success(),
        &output.stdout,
        revision,
        count,
        source_id.map(SourceId::as_str),
    )?;
    Ok(count)
}
