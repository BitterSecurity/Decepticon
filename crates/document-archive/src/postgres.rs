//! Stage the snapshot and require a post-commit response.
use crate::{copy, provenance::SourceId, receipt};
use std::io::{self, Write};
use std::process::{Command, Stdio};

type Row<'a> = io::Result<(&'a [u8], Vec<u8>)>;

fn snapshot<'a>(
    out: &mut impl Write,
    rows: impl Iterator<Item = Row<'a>>,
    store: bool,
) -> io::Result<()> {
    writeln!(out, "BEGIN; SET LOCAL search_path = pg_catalog;
        CREATE TEMP TABLE source_documents (path text PRIMARY KEY, body text NOT NULL) ON COMMIT DROP;
        COPY pg_temp.source_documents FROM STDIN;")?;
    for row in rows {
        let (path, body) = row?;
        copy::row(out, path, &body)?;
    }
    writeln!(out, "\\.")?;
    if store {
        out.write_all(include_bytes!("store.sql"))?;
    }
    out.write_all(include_bytes!("compare.sql"))?;
    out.flush()
}

pub(super) fn run<'a>(
    revision: &str,
    store: bool,
    source_id: Option<&SourceId>,
    rows: impl ExactSizeIterator<Item = Row<'a>>,
) -> io::Result<()> {
    let count = rows.len();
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
            "-v",
            &format!("expected_count={count}"),
        ])
        .stdout(Stdio::piped())
        // PostgreSQL diagnostics may quote private row values, even on success.
        .stderr(Stdio::null())
        .stdin(Stdio::piped())
        .spawn()?;
    let result = snapshot(
        &mut io::BufWriter::new(child.stdin.take().unwrap()),
        rows,
        store,
    );
    let output = child.wait_with_output()?;
    result?;
    receipt::verify(
        output.status.success(),
        &output.stdout,
        revision,
        count,
        source_id.map(SourceId::as_str),
    )
}
