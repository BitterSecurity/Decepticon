//! Explicit disposable PostgreSQL check of the pinned Quantum assistant API.
//! Run only against a clone named pcm_api_*; this test changes that clone.

use quantum_agent_api::meta::{MetaStore, SetLatest};
use quantum_agent_api::pg::PgMeta;

#[test]
#[ignore = "requires an isolated PostgreSQL fixture clone named pcm_api_*"]
fn duplicate_versions_keep_api_order_and_first_match() {
    let uri = std::env::var("DECEPTICON_ASSISTANT_PG_URI").expect("fixture PostgreSQL URI");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (client, connection) = tokio_postgres::connect(&uri, tokio_postgres::NoTls)
            .await
            .unwrap();
        tokio::spawn(async move { connection.await.unwrap() });
        let database: String = client.query_one("SELECT current_database()", &[]).await.unwrap().get(0);
        assert!(database.starts_with("pcm_api_"), "refuse non-fixture database");
        let id = "b4beb031-4e87-5408-99e1-66c7ab19cfeb";
        let count = client.query_one("SELECT count(*) FROM lgs_assistant_version WHERE assistant_id=$1 AND version=1", &[&id]).await.unwrap();
        assert_eq!(count.get::<_, i64>(0), 3, "expected published 21/43 clone");
        let source_rows = client.query(
            "SELECT ordinal, data->>'name' FROM lgs_assistant_version WHERE assistant_id=$1 AND version=1 ORDER BY ordinal",
            &[&id],
        ).await.unwrap();
        assert_eq!(source_rows.iter().map(|row| row.get::<_, i64>(0)).collect::<Vec<_>>(), [0, 21, 32]);
        let source_names = source_rows.iter().map(|row| row.get::<_, String>(1)).collect::<Vec<_>>();
        let meta = PgMeta::connect(&uri, 1).await.unwrap();
        let rows = meta.assistant_versions(id, &|_| true).await.unwrap().unwrap();
        assert_eq!(rows.iter().map(|row| row.name.as_str()).collect::<Vec<_>>(), source_names.iter().map(String::as_str).collect::<Vec<_>>());
        let result = meta.assistant_set_latest(id, 1, &|_| true).await.unwrap();
        let SetLatest::Set(current) = result else { panic!("version 1 was not selected") };
        assert_eq!(current.name, source_names[0]);
    });
}

#[test]
#[ignore = "requires an isolated PostgreSQL fixture clone named pcm_api_*"]
fn framework_update_appends_a_new_version_without_reordering_source() {
    let uri = std::env::var("DECEPTICON_ASSISTANT_PG_URI").expect("fixture PostgreSQL URI");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (client, connection) = tokio_postgres::connect(&uri, tokio_postgres::NoTls)
            .await
            .unwrap();
        tokio::spawn(async move { connection.await.unwrap() });
        let database: String = client
            .query_one("SELECT current_database()", &[])
            .await
            .unwrap()
            .get(0);
        assert!(
            database.starts_with("pcm_api_"),
            "refuse non-fixture database"
        );
        let id = "b4beb031-4e87-5408-99e1-66c7ab19cfeb";
        let meta = PgMeta::connect(&uri, 1).await.unwrap();
        let updated = meta
            .assistant_update(id, &mut |assistant| {
                assistant.description = Some("disposable framework update".to_owned());
                true
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated.version, 2);
        let versions = meta
            .assistant_versions(id, &|_| true)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(versions.len(), 4);
        assert_eq!(
            versions.iter().map(|row| row.version).collect::<Vec<_>>(),
            [2, 1, 1, 1]
        );
        assert_eq!(
            versions[0].description.as_deref(),
            Some("disposable framework update")
        );
        let source = std::env::var("DECEPTICON_ASSISTANT_SOURCE").expect("stopped SOURCE path");
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_python_checkpoint_migrate"))
            .args(["verify", &source, &uri])
            .output()
            .expect("run migration verifier after API update");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    });
}

#[test]
#[ignore = "requires an isolated PostgreSQL fixture clone named pcm_api_*"]
fn framework_delete_removes_live_assistant_without_touching_receipt() {
    let uri = std::env::var("DECEPTICON_ASSISTANT_PG_URI").expect("fixture PostgreSQL URI");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (client, connection) = tokio_postgres::connect(&uri, tokio_postgres::NoTls)
            .await
            .unwrap();
        tokio::spawn(async move { connection.await.unwrap() });
        let database: String = client
            .query_one("SELECT current_database()", &[])
            .await
            .unwrap()
            .get(0);
        assert!(
            database.starts_with("pcm_api_"),
            "refuse non-fixture database"
        );
        let id = "b4beb031-4e87-5408-99e1-66c7ab19cfeb";
        let receipt_sql = "SELECT to_jsonb(r) FROM public.decepticon_python_migration_receipt AS r";
        let before: serde_json::Value = client.query_one(receipt_sql, &[]).await.unwrap().get(0);
        assert_eq!(
            before["assistant_baseline"]["rows"]
                .as_array()
                .unwrap()
                .len(),
            21
        );
        let meta = PgMeta::connect(&uri, 1).await.unwrap();
        assert!(meta.assistant_delete(id).await.unwrap());
        assert!(
            meta.assistant_versions(id, &|_| true)
                .await
                .unwrap()
                .is_none()
        );
        let after: serde_json::Value = client.query_one(receipt_sql, &[]).await.unwrap().get(0);
        assert!(before == after, "deletion changed the migration receipt");
        let source = std::env::var("DECEPTICON_ASSISTANT_SOURCE").expect("stopped SOURCE path");
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_python_checkpoint_migrate"))
            .args(["verify", &source, &uri])
            .output()
            .expect("run migration verifier after API deletion");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            "migration receipt verified; live assistant and cron state authenticated"
        );
    });
}
