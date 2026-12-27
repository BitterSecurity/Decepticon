//! The service over a real, disposable Neo4j on this machine.

use serde_json::json;

use super::database::{Access, Statement};
use super::search::Find;
use super::*;

const FIRST: &str = "MERGE (n:Skill {name: 'kerberoasting'})\nSET n.path = '/skills/live/ad/SKILL.md', n.description = 'Request service tickets', n.when_to_use = 'kerberoast';\nMERGE (n:Skill {name: 'dcsync'})\nSET n.path = '/skills/live/dc/SKILL.md', n.description = 'Replicate secrets', n.when_to_use = 'dcsync';\nMERGE (n:Tag {name: 'live'});\nMATCH (a:Skill {name: 'kerberoasting'}), (b:Tag {name: 'live'})\nMERGE (a)-[r:TAGGED]->(b);\n";
const SECOND: &str = "MERGE (n:Skill {name: 'kerberoasting'})\nSET n.path = '/skills/live/ad/SKILL.md', n.description = 'Changed', n.when_to_use = 'kerberoast';\n";

fn uri() -> String {
    let uri = std::env::var("DECEPTICON_SKILLOGY_TEST_BOLT").expect("loopback Bolt URI");
    let port = uri.strip_prefix("bolt://127.0.0.1:").unwrap_or("");
    assert!(
        port.parse::<u16>().is_ok(),
        "the test needs a loopback Bolt URI"
    );
    uri
}

async fn backend() -> Backend {
    let password = std::env::var("DECEPTICON_SKILLOGY_TEST_PASSWORD").unwrap_or_default();
    let database = Neo4j::new(Neo4jConfig {
        uri: uri(),
        user: "neo4j".into(),
        password,
        database: "neo4j".into(),
    });
    let database = Arc::new(database.await.unwrap());
    Backend::new(database, Embedder::from_lookup(&|_| None), String::new())
}

async fn publish(backend: &Backend, text: &str) -> Result<bool, Fail> {
    let release = CatalogRelease::from_cypher(text)?;
    catalog_sync::reconcile(backend.database(), &release).await
}

#[tokio::test]
#[ignore = "requires DECEPTICON_SKILLOGY_TEST_BOLT, a disposable loopback Neo4j that this test clears"]
async fn a_catalog_is_published_searched_and_kept_when_the_next_one_fails() {
    let backend = backend().await;
    let clear = Statement::new("MATCH (n) DETACH DELETE n", json!({}), &[]);
    backend.database().run(Access::Write, clear).await.unwrap();
    backend.ensure_fulltext_index().await.unwrap();
    assert!(publish(&backend, FIRST).await.unwrap());
    assert!(!publish(&backend, FIRST).await.unwrap());

    let awaited = Statement::new(
        "CALL db.index.fulltext.awaitEventuallyConsistentIndexRefresh()",
        json!({}),
        &[],
    );
    backend
        .database()
        .run(Access::Write, awaited)
        .await
        .unwrap();
    let find = Find {
        query: Some("kerberoasting (tickets".into()),
        tag: Some("live".into()),
        limit: 5,
        ..Find::default()
    };
    let hits = backend.find_skill(&find).await.unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["name"], "kerberoasting");
    assert_eq!(hits[0]["matched_tags"], json!(["live"]));
    let near = backend.traverse("/skills/live/ad/SKILL.md", None, 2, &[]);
    assert_eq!(near.await.unwrap()[0]["edge_chain"], json!(["TAGGED"]));

    let broken = format!("{SECOND}RETRUN 1;\n");
    let error = publish(&backend, &broken).await.unwrap_err();
    assert!(database::is_server_error(&error), "{error}");
    assert_eq!(backend.skill_count().await.unwrap(), 2);
    let skill = backend.load_skill("kerberoasting", &[]).await.unwrap();
    assert_eq!(skill.unwrap()["description"], "Request service tickets");

    assert!(publish(&backend, SECOND).await.unwrap());
    assert_eq!(backend.skill_count().await.unwrap(), 1);
}
