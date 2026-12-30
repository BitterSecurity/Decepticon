//! Guard target reads from the pinned framework's implicit schema setup.

use super::*;

// QuantumAgent 5df85b17 has 41 PgMeta migrations, numbered 0 through 40.
// PgMeta::connect applies pending migrations even on verification reads. Refuse
// a different target before calling it, so verification cannot mutate an old
// schema or interpret a newer one with a stale pinned decoder.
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
        let versions = client
            .query_one(
                "SELECT count(*), count(*) FILTER (WHERE v >= 0 AND v < $1) \
                 FROM public.lgs_migrations",
                &[&PINNED_META_MIGRATION_COUNT],
            )
            .await
            .map_err(io::Error::other)?;
        let total: i64 = versions.get(0);
        let pinned: i64 = versions.get(1);
        if pinned != i64::from(PINNED_META_MIGRATION_COUNT) {
            return Err(io::Error::other(
                "target schema is older than the pinned verifier; verification cannot upgrade it",
            ));
        }
        if total != pinned {
            return Err(io::Error::other(
                "target schema has unpinned migrations; verification cannot accept it",
            ));
        }
        Ok(())
    })
}
