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
        for (ordinal, name) in [(0_i64, "first-source-row"), (21, "later-source-row"), (32, "last-source-row")] {
            let changed = client.execute(
                "UPDATE lgs_assistant_version SET data=jsonb_set(data,'{name}',to_jsonb($3::text)) WHERE assistant_id=$1 AND version=1 AND ordinal=$2",
                &[&id, &ordinal, &name],
            ).await.unwrap();
            assert_eq!(changed, 1);
        }
        let meta = PgMeta::connect(&uri, 1).await.unwrap();
        let rows = meta.assistant_versions(id, &|_| true).await.unwrap().unwrap();
        assert_eq!(rows.iter().map(|row| row.name.as_str()).collect::<Vec<_>>(), ["first-source-row", "later-source-row", "last-source-row"]);
        let result = meta.assistant_set_latest(id, 1, &|_| true).await.unwrap();
        let SetLatest::Set(current) = result else { panic!("version 1 was not selected") };
        assert_eq!(current.name, "first-source-row");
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
        let meta = PgMeta::connect(&uri, 1).await.unwrap();
        assert!(meta.assistant_delete(id).await.unwrap());
        assert!(
            meta.assistant_versions(id, &|_| true)
                .await
                .unwrap()
                .is_none()
        );
        let receipt = client
            .query_one(
                "SELECT assistant_baseline FROM public.decepticon_python_migration_receipt WHERE id=1",
                &[],
            )
            .await
            .unwrap();
        let baseline: serde_json::Value = receipt.get(0);
        assert_eq!(baseline["rows"].as_array().unwrap().len(), 21);
    });
}
