//! Read the optional intent left by migrations that support interruption detection.
use super::{MigrationIntent, TargetDb, TargetIdentity};
use serde_json::Value;
use std::io;

fn malformed() -> io::Error {
    io::Error::other("migration intent is missing or malformed")
}

// Version 1 writes 16 bytes as lowercase hexadecimal. This checks the encoding,
// not the authenticity of a replacement ID with the same shape.
fn validate_operation_id(id: &str) -> io::Result<()> {
    if id.len() != 32 || !id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(malformed());
    }
    Ok(())
}

pub(super) fn read_intent(target: &TargetDb) -> io::Result<Option<MigrationIntent>> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let (client, connection) = tokio_postgres::connect(&target.uri, tokio_postgres::NoTls)
            .await.map_err(io::Error::other)?;
        tokio::spawn(async move { let _ = connection.await; });
        let exists: bool = client.query_one("SELECT to_regclass('public.decepticon_python_migration_intent') IS NOT NULL", &[])
            .await.map_err(io::Error::other)?.get(0);
        if !exists {
            return Ok(None);
        }
        let rows = client.query("SELECT id, format_version, operation_id, source_sha256, source_files, cluster_system_id, database_oid, database_name, completed FROM public.decepticon_python_migration_intent LIMIT 2", &[])
            .await.map_err(|_| io::Error::other("migration intent is unreadable"))?;
        if rows.len() != 1
            || rows[0].try_get::<_, i32>(0).ok() != Some(1)
            || rows[0].try_get::<_, i32>(1).ok() != Some(1)
        {
            return Err(malformed());
        }
        let row = &rows[0];
        let operation_id: String = row.try_get(2).map_err(|_| malformed())?;
        let completed: bool = row.try_get(8).map_err(|_| malformed())?;
        // Preserve the recovery diagnostic for interrupted migrations.
        if completed {
            validate_operation_id(&operation_id)?;
        }
        let body: Value = row.try_get(4).map_err(|_| malformed())?;
        let source_files = serde_json::from_value(body)
            .map_err(|_| io::Error::other("migration intent source manifest is malformed"))?;
        Ok(Some(MigrationIntent {
            operation_id,
            source_sha256: row.try_get(3).map_err(|_| malformed())?,
            source_files,
            target: TargetIdentity {
                cluster_system_id: row.try_get(5).map_err(|_| malformed())?,
                database_oid: row.try_get(6).map_err(|_| malformed())?,
                database_name: row.try_get(7).map_err(|_| malformed())?,
            },
            completed,
        }))
    })
}

#[cfg(test)]
mod tests {
    use super::validate_operation_id;

    #[test]
    fn accepts_writer_encoding_only() {
        let id = crate::hex(&[0x0a, 0xbc, 0xde, 0xf1, 0x23, 0x45, 0x67, 0x89].repeat(2));
        validate_operation_id(&id).unwrap();
        for invalid in [
            String::new(),
            id[..31].to_owned(),
            format!("{id}0"),
            id.to_uppercase(),
            "z".repeat(32),
            "é".repeat(16),
        ] {
            let error = validate_operation_id(&invalid).unwrap_err();
            assert_eq!(
                error.to_string(),
                "migration intent is missing or malformed"
            );
        }
    }
}
