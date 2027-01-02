//! Stage the snapshot and require a post-commit response.
mod copy;
mod receipt;

use super::Operation;
use crate::source_id::SourceId;
use std::io::{self, Write};
use std::process::{Command, Stdio};

type Row<'a> = io::Result<(&'a [u8], Vec<u8>)>;

fn write_transaction<'a>(
    out: &mut impl Write,
    rows: impl Iterator<Item = Row<'a>>,
    operation: &Operation,
) -> io::Result<()> {
    writeln!(out, "BEGIN; SET LOCAL search_path = pg_catalog;
        CREATE TEMP TABLE source_documents (path text PRIMARY KEY, body text NOT NULL) ON COMMIT DROP;
        COPY pg_temp.source_documents FROM STDIN;")?;
    for row in rows {
        let (path, body) = row?;
        copy::row(out, path, &body)?;
    }
    writeln!(out, "\\.")?;
    match operation {
        Operation::Store => out.write_all(include_bytes!("postgres/store.sql"))?,
        Operation::RecordCopy(_) => out.write_all(include_bytes!("postgres/record_copy.sql"))?,
        Operation::Verify | Operation::VerifyCopy(_) => {}
    }
    out.write_all(include_bytes!("postgres/compare.sql"))?;
    out.flush()
}

pub(super) fn run<'a>(
    revision: &str,
    operation: &Operation,
    source_id: Option<&SourceId>,
    rows: impl ExactSizeIterator<Item = Row<'a>>,
) -> io::Result<()> {
    let count = rows.len();
    let mut command = Command::new("psql");
    if let Some(id) = source_id {
        command.args(["-v", &format!("source_id={}", id.as_str())]);
    }
    if let Some(copy) = operation.copy_id() {
        command.args(["-v", &format!("copy_id={}", copy.as_str())]);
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
    let result = write_transaction(
        &mut io::BufWriter::new(child.stdin.take().unwrap()),
        rows,
        operation,
    );
    let output = child.wait_with_output()?;
    result?;
    receipt::verify(
        output.status.success(),
        &output.stdout,
        revision,
        count,
        source_id.map(SourceId::as_str),
        operation.copy_id().map(SourceId::as_str),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_compares_without_sending_the_store_statement() {
        let mut verify = Vec::new();
        let mut store = Vec::new();
        write_transaction(&mut verify, std::iter::empty(), &Operation::Verify).unwrap();
        write_transaction(&mut store, std::iter::empty(), &Operation::Store).unwrap();
        let compare = include_bytes!("postgres/compare.sql");
        let prefix = verify.strip_suffix(compare.as_slice()).unwrap();
        assert_eq!(
            store,
            [prefix, include_bytes!("postgres/store.sql"), compare].concat()
        );
    }
}
