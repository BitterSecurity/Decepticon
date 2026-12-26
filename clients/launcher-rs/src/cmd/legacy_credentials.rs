//! Replaces the credentials that earlier releases published as defaults, in the
//! configuration and in the databases that were initialized with them.

use std::path::Path;

use crate::internal::config::{self, Env};
use crate::internal::platform::go::{Error, Result, join};
use crate::internal::ui;

mod bhce;
mod database;
mod state;
#[cfg(test)]
mod tests;

pub use bhce::{
    BhceUpdates, bhce_credential_updates, ensure_bhce_credentials, ensure_bhce_for_command,
};
use database::{ComposeDatabases, Databases};

/// Set while the published LiteLLM salt must stay, because stored provider
/// credentials are encrypted with it.
pub const LEGACY_SALT_MARKER: &str = "DECEPTICON_LEGACY_LITELLM_SALT";

const PUBLISHED_SALT: &str = "sk-decepticon-salt-change-me";
const BACKUP_SUFFIX: &str = ".before-credential-migration";

type Defaults = (&'static str, &'static [&'static str]);

pub const LEGACY_CREDENTIAL_DEFAULTS: [Defaults; 4] = [
    ("LITELLM_MASTER_KEY", &["sk-decepticon-master"]),
    ("LITELLM_SALT_KEY", &[PUBLISHED_SALT, "sk-decepticon-salt"]),
    ("NEO4J_PASSWORD", &["decepticon-graph"]),
    ("POSTGRES_PASSWORD", &["decepticon"]),
];

/// Separate from the others: an installation where only these are old must not
/// rotate the main databases.
const BHCE_CREDENTIAL_DEFAULTS: [Defaults; 4] = [
    ("BHCE_DEFAULT_ADMIN_PASSWORD", &["DecepticonBhceLocal2026!"]),
    (
        "BHCE_JWT_SIGNING_KEY",
        &["decepticon-bhce-jwt-signing-key-do-not-use-in-prod-do-not-use-in-prod"],
    ),
    ("BHCE_NEO4J_PASSWORD", &["decepticon-bhce-graph"]),
    ("BHCE_POSTGRES_PASSWORD", &["bhce-decepticon-local"]),
];

fn is_blank(env: &Env, key: &str) -> bool {
    env.get(key).is_none_or(|value| value.trim().is_empty())
}

/// Whether the credential is missing or was published as a default.
pub fn is_legacy_credential(env: &Env, key: &str) -> bool {
    let value = env.get(key).map_or("", |value| value.trim());
    let published = LEGACY_CREDENTIAL_DEFAULTS
        .iter()
        .chain(&BHCE_CREDENTIAL_DEFAULTS)
        .any(|(name, defaults)| *name == key && defaults.contains(&value));
    value.is_empty() || published
}

/// The main credentials that are missing or published, in alphabetical order.
/// A salt that a finished upgrade retained does not count.
pub fn default_credentials(env: &Env) -> Vec<&'static str> {
    let retained =
        |key: &str| key == "LITELLM_SALT_KEY" && has_retained_salt(env) && !is_blank(env, key);
    LEGACY_CREDENTIAL_DEFAULTS
        .iter()
        .map(|(key, _)| *key)
        .filter(|key| is_legacy_credential(env, key) && !retained(key))
        .collect()
}

fn has_retained_salt(env: &Env) -> bool {
    env.get(LEGACY_SALT_MARKER)
        .is_some_and(|value| value == "true")
}

/// Upgrades the credentials, or brings the databases of a further stack in line
/// with an upgrade that another stack in this home started.
pub fn migrate_legacy_credentials(env: &mut Env) -> Result<()> {
    migrate_with(env, &mut ComposeDatabases::default())
}

fn migrate_with(env: &mut Env, databases: &mut impl Databases) -> Result<()> {
    let home = config::decepticon_home();
    let completion = state::completion_path(&home);
    let state_path = join(&[&home, Path::new(".credential-migration.json")]);
    if default_credentials(env).is_empty() {
        return finish_other_stack(env, databases, &completion, &state_path);
    }
    let updates = state::load_or_create(&state_path, env)?;
    let env_path = config::env_path();
    state::back_up(&env_path)?;
    rotate_databases(env, &updates, databases)?;
    config::set_env_keys(&env_path, &updates)
        .map_err(|err| err.wrap("save upgraded credentials"))?;
    env.extend(updates);
    state::mark_complete(&completion)?;
    remove_state(&state_path);
    ui::success(
        "Legacy installation credentials upgraded; existing databases and workspace preserved.",
    );
    ui::dim_text(&format!(
        "Original configuration backed up at {}{BACKUP_SUFFIX}",
        env_path.display()
    ));
    if has_retained_salt(env) {
        ui::warning(
            "LiteLLM encryption salt was retained to keep stored provider credentials readable. Re-enter stored provider keys on a new installation to rotate it.",
        );
    }
    Ok(())
}

fn rotate_databases(env: &mut Env, updates: &Env, databases: &mut impl Databases) -> Result<()> {
    let postgres = updates.get("POSTGRES_PASSWORD");
    let neo4j = updates.get("NEO4J_PASSWORD");
    if postgres.is_some() || neo4j.is_some() {
        databases
            .up(env)
            .map_err(|err| err.wrap("start databases with existing credentials"))?;
    }
    if let Some(password) = postgres {
        databases
            .rotate_postgres(password)
            .map_err(|err| err.wrap("rotate PostgreSQL password"))?;
    }
    if let Some(password) = neo4j {
        databases
            .rotate_neo4j(env, password)
            .map_err(|err| err.wrap("rotate Neo4j password"))?;
    }
    Ok(())
}

fn remove_state(path: &Path) {
    if let Err(err) = std::fs::remove_file(path) {
        let err = Error::file("remove", path, &err);
        ui::warning(&format!(
            "Could not remove completed credential migration state: {err}"
        ));
    }
}

/// `.env` is up to date, but the databases of this stack may still have the
/// passwords from before the upgrade.
fn finish_other_stack(
    env: &mut Env,
    databases: &mut impl Databases,
    completion: &Path,
    state_path: &Path,
) -> Result<()> {
    match std::fs::metadata(completion) {
        Ok(_) => return Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(Error::file("stat", completion, &err)),
    }
    let previous = match config::load_env(state::backup_path(&config::env_path())) {
        Err(err) if err.is_not_found() => return Ok(()),
        previous => previous.map_err(|err| err.wrap("read previous credentials"))?,
    };
    sync_databases(env, &previous, databases)?;
    state::mark_complete(completion)?;
    let left = std::fs::symlink_metadata(state_path);
    if !left.is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound) {
        remove_state(state_path);
    }
    Ok(())
}

fn sync_databases(env: &mut Env, previous: &Env, databases: &mut impl Databases) -> Result<()> {
    let changed = |key: &str| {
        let value = |env: &Env| env.get(key).cloned().unwrap_or_default();
        let current = value(env);
        (current != value(previous)).then_some(current)
    };
    let postgres = changed("POSTGRES_PASSWORD");
    let neo4j = changed("NEO4J_PASSWORD");
    if postgres.is_none() && neo4j.is_none() {
        return Ok(());
    }
    databases
        .up(env)
        .map_err(|err| err.wrap("start databases for this stack"))?;
    if let Some(password) = postgres {
        databases
            .rotate_postgres(&password)
            .map_err(|err| err.wrap("rotate PostgreSQL password for this stack"))?;
    }
    if let Some(password) = neo4j {
        let mut old = env.clone();
        let old_password = previous.get("NEO4J_PASSWORD").cloned();
        old.insert(
            "NEO4J_PASSWORD".to_owned(),
            old_password.unwrap_or_default(),
        );
        databases
            .rotate_neo4j(&old, &password)
            .map_err(|err| err.wrap("rotate Neo4j password for this stack"))?;
    }
    Ok(())
}
