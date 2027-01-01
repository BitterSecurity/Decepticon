//! Keep verification reads from applying the framework's implicit migrations.

use std::io;

use tokio_postgres::error::SqlState;

use crate::TargetDb;

// The pinned QuantumAgent 5df85b17 PgMeta schema records versions 0..=40.
// A dependency update must review this count before the verifier accepts it.
const PINNED_META_MIGRATION_COUNT: i32 = 41;

pub(super) fn require_meta_schema_current(target: &TargetDb) -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let (client, connection) = tokio_postgres::connect(&target.uri, tokio_postgres::NoTls)
            .await
            .map_err(|_| {
                io::Error::other("cannot connect to target schema; check PostgreSQL access")
            })?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        let versions = client
            .query_one(
                "SELECT count(*), count(DISTINCT v) FILTER (WHERE v >= 0 AND v < $1) \
                 FROM public.lgs_migrations",
                &[&PINNED_META_MIGRATION_COUNT],
            )
            .await
            .map_err(|error| {
                if error.code() == Some(&SqlState::UNDEFINED_TABLE) {
                    io::Error::other(
                        "target schema migration history is missing; verification cannot create it",
                    )
                } else {
                    io::Error::other(
                        "cannot read target schema migration history; check table access",
                    )
                }
            })?;
        let total: i64 = versions.get(0);
        let supported: i64 = versions.get(1);
        if supported != i64::from(PINNED_META_MIGRATION_COUNT) {
            return Err(io::Error::other(
                "target schema is older than the pinned verifier; verification cannot upgrade it",
            ));
        }
        if total != supported {
            return Err(io::Error::other(
                "target schema has unpinned migrations or duplicate versions; use the matching verifier",
            ));
        }
        Ok(())
    })
}
