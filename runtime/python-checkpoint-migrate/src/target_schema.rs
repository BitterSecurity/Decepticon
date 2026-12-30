//! Guard target reads from the pinned framework's implicit schema setup.

use super::*;

// QuantumAgent 5df85b17 has 41 PgMeta migrations, numbered 0 through 40.
// PgMeta::connect applies pending migrations even on verification reads. Refuse
// an older target before calling it, so verification cannot upgrade the schema.
const PINNED_META_MIGRATION_COUNT: i32 = 41;

pub(super) fn require_meta_schema_current(target: &TargetDb) -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let (client, connection) = tokio_postgres::connect(&target.uri, tokio_postgres::NoTls)
            .await
            .map_err(io::Error::other)?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        let version_count: i64 = client
            .query_one(
                "SELECT count(*) FROM public.lgs_migrations WHERE v >= 0 AND v < $1",
                &[&PINNED_META_MIGRATION_COUNT],
            )
            .await
            .map_err(io::Error::other)?
            .get(0);
        if version_count != i64::from(PINNED_META_MIGRATION_COUNT) {
            return Err(io::Error::other(
                "target schema is older than the pinned verifier; verification cannot upgrade it",
            ));
        }
        Ok(())
    })
}
