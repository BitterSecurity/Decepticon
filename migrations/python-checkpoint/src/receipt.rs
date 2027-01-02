//! Read migration completion evidence without repairing the target.
use super::{SourceFile, TargetDb};
use serde_json::Value;
use std::io;
use tokio_postgres::Row;

pub(super) struct MigrationReceipt {
    pub(super) files: Vec<SourceFile>,
    // Legacy receipts can omit the baseline. Verification separately requires it.
    pub(super) assistant_baseline: Option<Value>,
}

fn malformed() -> io::Error {
    io::Error::other("migration receipt is malformed")
}

fn decode(
    id: i32,
    version: i32,
    files: Value,
    assistant_baseline: Option<Value>,
) -> io::Result<MigrationReceipt> {
    if id != 1 || version != 1 {
        return Err(malformed());
    }
    // Deserialization errors can include private values from the stored manifest.
    Ok(MigrationReceipt {
        files: serde_json::from_value(files).map_err(|_| malformed())?,
        assistant_baseline,
    })
}

fn from_rows(rows: &[Row]) -> io::Result<MigrationReceipt> {
    let row = match rows {
        [] => return Err(io::Error::other("migration receipt is missing")),
        [row] => row,
        _ => return Err(malformed()),
    };
    decode(
        row.try_get(0).map_err(|_| malformed())?,
        row.try_get(1).map_err(|_| malformed())?,
        row.try_get(2).map_err(|_| malformed())?,
        row.try_get(3).map_err(|_| malformed())?,
    )
}

pub(super) fn read_receipt(target: &TargetDb) -> io::Result<MigrationReceipt> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let (client, connection) = tokio_postgres::connect(&target.uri, tokio_postgres::NoTls)
            .await
            .map_err(|_| io::Error::other("cannot connect to read migration receipt"))?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        // Filtering by ID or version would hide extra rows if constraints were lost.
        // A second row alone proves the table is no longer a singleton.
        let rows = client
            .query(
                "SELECT id, format_version, source_files, to_jsonb(r)->'assistant_baseline' \
                 FROM public.decepticon_python_migration_receipt AS r LIMIT 2",
                &[],
            )
            .await
            .map_err(|_| io::Error::other("migration receipt is missing or unreadable"))?;
        from_rows(&rows)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rejects_invalid_headers_and_redacts_bad_manifests() {
        for (id, version, files) in [
            (1, 2, json!([])),
            (2, 1, json!([])),
            (1, 1, json!("private-marker")),
            (
                1,
                1,
                json!([{"name":"file","bytes":"private-marker","sha256":"digest"}]),
            ),
        ] {
            let Err(error) = decode(id, version, files, None) else {
                panic!("accepted malformed receipt");
            };
            assert_eq!(error.to_string(), "migration receipt is malformed");
        }
    }

    #[test]
    fn preserves_legacy_baseline_absence_and_current_values() {
        assert!(from_rows(&[]).is_err());
        for baseline in [None, Some(json!({"rows":[]}))] {
            let receipt = decode(1, 1, json!([]), baseline.clone()).unwrap();
            assert!(receipt.files.is_empty());
            assert_eq!(receipt.assistant_baseline, baseline);
        }
    }
}
