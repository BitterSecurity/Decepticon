//! Publishes the bundled graph when its digest changes.
//!
//! The whole release and its marker go into one transaction, so readers keep
//! the previous catalog until the new one is complete.

use std::time::Duration;

use quantum_agent_harness::prelude::Fail;
use serde_json::{Value, json};

use super::database::{Access, Database, Record, Statement, Transaction};
use super::embeddings::sha256;
use super::log;
use crate::python_tool::{python_error, strip};

const PUBLISH_LIMIT: Duration = Duration::from_secs(600);
const OWNER: &str = "decepticon-bundle";
const CATALOG: &str = "bundled";
/// Old dumps carry this time and no owner. A custom dump could look the same,
/// so unmatched records are archived under another label and never deleted.
const LEGACY_BUILT_AT: &str = "1970-01-01T00:00:00+00:00";
const SKILL_PREFIX: &str = "MERGE (n:Skill {";
const EDGE_PREFIX: &str = "MATCH (a:Skill {";

pub(super) struct CatalogRelease {
    digest: String,
    statements: Vec<String>,
    skill_count: i64,
}

impl CatalogRelease {
    pub fn from_cypher(text: &str) -> Result<Self, Fail> {
        let statements: Vec<_> = text
            .split(";\n")
            .map(strip)
            .filter(|statement| !statement.is_empty())
            .map(|statement| statement.trim_end_matches(';').trim_end().to_owned())
            .collect();
        let skills = statements
            .iter()
            .filter(|statement| statement.starts_with(SKILL_PREFIX))
            .count();
        if skills == 0 {
            return Err(python_error(
                "ValueError",
                "bundled catalog has no Skill nodes; refusing to publish",
            ));
        }
        Ok(Self {
            digest: sha256(text),
            statements,
            skill_count: i64::try_from(skills).unwrap_or(i64::MAX),
        })
    }

    pub fn short_digest(&self) -> &str {
        &self.digest[..12]
    }
}

/// Marks skills and their outgoing edges as part of the bundle.
fn owned(statement: &str) -> Result<String, Fail> {
    let has_set = statement.contains("\nSET ");
    if statement.starts_with(SKILL_PREFIX) {
        if !has_set {
            let message = "builder Skill statement has no SET clause";
            return Err(python_error("ValueError", message));
        }
        return Ok(format!(
            "{statement}, n.catalog_owner = $catalog_owner, n.catalog_release = $catalog_release"
        ));
    }
    if statement.starts_with(EDGE_PREFIX) {
        let join = if has_set { ", " } else { "\nSET " };
        return Ok(format!(
            "{statement}{join}r.catalog_owner = $catalog_owner, r.catalog_release = $catalog_release"
        ));
    }
    Ok(statement.to_owned())
}

fn digest_of(rows: &[Record]) -> Option<&str> {
    rows.first()?["digest"].as_str()
}

/// Gives `true` if it published the release and `false` if it was current.
pub(super) async fn reconcile(
    database: &dyn Database,
    release: &CatalogRelease,
) -> Result<bool, Fail> {
    let current = Statement::new(
        "MATCH (c:SkillogyCatalog {name: $name}) RETURN c.digest AS digest",
        json!({"name": CATALOG}),
        &["digest"],
    );
    let rows = database.run(Access::Write, current).await?;
    if digest_of(&rows) == Some(&release.digest) {
        return Ok(false);
    }
    // With a unique name, a second replica waits at the marker below instead of
    // publishing a catalog of its own.
    let constraint = Statement::new(
        "CREATE CONSTRAINT skillogy_catalog_name IF NOT EXISTS FOR (c:SkillogyCatalog) REQUIRE c.name IS UNIQUE",
        json!({}),
        &[],
    );
    database.run(Access::Write, constraint).await?;
    let mut transaction = database.begin(PUBLISH_LIMIT).await?;
    match publish(transaction.as_mut(), release).await {
        Ok(true) => transaction.commit().await?,
        Ok(false) => {
            transaction.rollback().await?;
            return Ok(false);
        }
        Err(error) => {
            if let Err(rollback) = transaction.rollback().await {
                log("WARNING", format!("catalog rollback failed: {rollback}"));
            }
            return Err(error);
        }
    }
    log(
        "INFO",
        format!(
            "published bundled Skillogy catalog {} with {} skills",
            release.short_digest(),
            release.skill_count
        ),
    );
    Ok(true)
}

async fn run(
    transaction: &mut dyn Transaction,
    cypher: impl Into<String>,
    params: Value,
) -> Result<(), Fail> {
    let statement = Statement::new(cypher, params, &[]);
    transaction.run(statement).await.map(drop)
}

/// Writes the release. Gives `false` if another replica was faster.
async fn publish(
    transaction: &mut dyn Transaction,
    release: &CatalogRelease,
) -> Result<bool, Fail> {
    let marker = Statement::new(
        "MERGE (c:SkillogyCatalog {name: $name}) SET c.locked_at = datetime() RETURN c.digest AS digest",
        json!({"name": CATALOG}),
        &["digest"],
    );
    let rows = transaction.run(marker).await?;
    if digest_of(&rows) == Some(&release.digest) {
        return Ok(false);
    }
    let first_managed_release = digest_of(&rows).is_none();
    let ownership = json!({"catalog_owner": OWNER, "catalog_release": release.digest});
    for statement in &release.statements {
        run(transaction, owned(statement)?, ownership.clone()).await?;
    }
    verify(transaction, release).await?;
    if first_managed_release {
        retire_legacy(transaction).await?;
    }
    remove_superseded(transaction, release).await?;
    run(
        transaction,
        "MATCH (c:SkillogyCatalog {name: $name}) SET c.digest = $release, c.skill_count = $skill_count, c.published_at = datetime() REMOVE c.locked_at",
        json!({"name": CATALOG, "release": release.digest, "skill_count": release.skill_count}),
    )
    .await?;
    Ok(true)
}

async fn verify(transaction: &mut dyn Transaction, release: &CatalogRelease) -> Result<(), Fail> {
    let count = Statement::new(
        "MATCH (s:Skill {catalog_owner: $owner, catalog_release: $release}) RETURN count(s) AS skill_count",
        json!({"owner": OWNER, "release": release.digest}),
        &["skill_count"],
    );
    let rows = transaction.run(count).await?;
    let actual = rows
        .first()
        .and_then(|row| row["skill_count"].as_i64())
        .unwrap_or(0);
    if actual == release.skill_count {
        return Ok(());
    }
    Err(python_error(
        "RuntimeError",
        format!(
            "catalog verification failed: expected {} skills, found {actual}",
            release.skill_count
        ),
    ))
}

/// Archives skills of old dumps that this release does not have, and removes
/// their unmarked edges. This runs once, at the first marked release.
async fn retire_legacy(transaction: &mut dyn Transaction) -> Result<(), Fail> {
    run(
        transaction,
        "MATCH (s:Skill) WHERE s.catalog_owner IS NULL AND s.built_at = $built_at AND s.commit_sha = '' AND s.path STARTS WITH '/skills/' SET s:SkillogyLegacySkill, s.catalog_archive_reason = 'superseded bundle' REMOVE s:Skill",
        json!({"built_at": LEGACY_BUILT_AT}),
    )
    .await?;
    run(
        transaction,
        "MATCH (s:Skill {catalog_owner: $owner})-[r]->() WHERE type(r) IN ['IN_PHASE', 'TAGGED', 'IMPLEMENTS', 'BELONGS_TO'] AND r.catalog_owner IS NULL DELETE r",
        json!({"owner": OWNER}),
    )
    .await
}

async fn remove_superseded(
    transaction: &mut dyn Transaction,
    release: &CatalogRelease,
) -> Result<(), Fail> {
    let params = json!({"owner": OWNER, "release": release.digest});
    run(
        transaction,
        "MATCH (s:Skill {catalog_owner: $owner}) WHERE s.catalog_release <> $release DETACH DELETE s",
        params.clone(),
    )
    .await?;
    run(
        transaction,
        "MATCH (:Skill {catalog_owner: $owner})-[r]->() WHERE r.catalog_owner = $owner AND r.catalog_release <> $release DELETE r",
        params,
    )
    .await
}
