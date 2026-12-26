//! The credentials of BloodHound CE. Compose refuses to render without them, so
//! they are filled in before any command that reads the Compose file.

use super::{BHCE_CREDENTIAL_DEFAULTS, is_blank, is_legacy_credential};
use crate::cobra::Invocation;
use crate::internal::compose::Compose;
use crate::internal::config::{self, Env, InstallationSecrets};
use crate::internal::infracontrol::compose_project_name;
use crate::internal::platform::go::{Command, Context, Result};
use crate::internal::ui;

/// Whether a database volume exists, which decides if its password may change
/// in `.env`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VolumePresence {
    Absent,
    Present,
    /// The engine did not say. This is treated like a volume that exists.
    Unknown,
}

#[derive(Debug, Default)]
pub struct BhceUpdates {
    pub updates: Env,
    /// A published credential stays, because a database may use it.
    pub kept_existing: bool,
    pub generated_any: bool,
}

/// The volume in which a database keeps this credential, if one does. The admin
/// account is in the shared Postgres volume, even when the Neo4j one is gone.
fn volume_of(key: &str) -> Option<&'static str> {
    match key {
        "BHCE_NEO4J_PASSWORD" => Some("bhce_neo4j_data"),
        "BHCE_DEFAULT_ADMIN_PASSWORD" => Some("postgres_data"),
        _ => None,
    }
}

fn compose_volume_presence(volume: &str) -> VolumePresence {
    let compose = Compose::new();
    let volume = format!("{}_{volume}", compose_project_name());
    let output = Command::new(&compose.runtime.bin, &["volume", "inspect", &volume])
        .combined_output(&Context::background());
    if output.result.is_ok() {
        return VolumePresence::Present;
    }
    if String::from_utf8_lossy(&output.stdout).contains("No such volume") {
        return VolumePresence::Absent;
    }
    VolumePresence::Unknown
}

/// Fills in missing and published credentials and saves them. Other values
/// stay. The `ad` start checks the admin account itself before it replaces that
/// password, because a volume does not prove that the account exists.
pub fn ensure_bhce_credentials(env: &mut Env) -> Result<()> {
    let Some(changed) = ensure(env, &compose_volume_presence)? else {
        return Ok(());
    };
    let path = config::env_path();
    if changed.kept_existing {
        ui::warning(&format!(
            "Existing BloodHound CE database data was detected (or could not be ruled out): retained legacy credentials in {}. Neo4j's password lives in bhce_neo4j_data; the BHCE admin account lives in postgres_data. Changing .env alone does not rotate either existing credential; rotate it in the corresponding database and update .env to match.",
            path.display()
        ));
    }
    if changed.generated_any {
        ui::success(&format!(
            "Generated missing BloodHound (BHCE) credentials in {}",
            path.display()
        ));
    }
    Ok(())
}

/// Returns what changed, or `None` if every credential was in order.
pub(super) fn ensure(
    env: &mut Env,
    presence: &dyn Fn(&str) -> VolumePresence,
) -> Result<Option<BhceUpdates>> {
    let mut defaults = BHCE_CREDENTIAL_DEFAULTS.iter();
    if !defaults.any(|(key, _)| is_legacy_credential(env, key)) {
        return Ok(None);
    }
    let secrets =
        config::new_installation_secrets().map_err(|err| err.wrap("generate BHCE credentials"))?;
    let changed = updates_for(env, &secrets, presence);
    if !changed.updates.is_empty() {
        config::set_env_keys(config::env_path(), &changed.updates)
            .map_err(|err| err.wrap("save BHCE credentials"))?;
        env.extend(changed.updates.clone());
    }
    Ok(Some(changed))
}

/// The repairs without saving them, for the onboarding.
pub fn bhce_credential_updates(env: &Env, secrets: &InstallationSecrets) -> BhceUpdates {
    updates_for(env, secrets, &compose_volume_presence)
}

pub(super) fn updates_for(
    env: &Env,
    secrets: &InstallationSecrets,
    presence: &dyn Fn(&str) -> VolumePresence,
) -> BhceUpdates {
    let mut changed = BhceUpdates::default();
    for (key, defaults) in BHCE_CREDENTIAL_DEFAULTS {
        if !is_legacy_credential(env, key) {
            continue;
        }
        let in_use = volume_of(key).is_some_and(|name| presence(name) != VolumePresence::Absent);
        let value = if in_use {
            changed.kept_existing = true;
            if !is_blank(env, key) {
                continue;
            }
            defaults[0]
        } else {
            changed.generated_any = true;
            generated(secrets, key)
        };
        changed.updates.insert(key.to_owned(), value.to_owned());
    }
    changed
}

fn generated<'a>(secrets: &'a InstallationSecrets, key: &str) -> &'a str {
    match key {
        "BHCE_POSTGRES_PASSWORD" => &secrets.bhce_postgres_password,
        "BHCE_NEO4J_PASSWORD" => &secrets.bhce_neo4j_password,
        "BHCE_DEFAULT_ADMIN_PASSWORD" => &secrets.bhce_default_admin_password,
        _ => &secrets.bhce_jwt_signing_key,
    }
}

/// Repairs `.env` quietly before a command. Onboarding creates the file itself,
/// and a start repeats this and reports what goes wrong.
pub fn ensure_bhce_for_command(call: &Invocation<'_>) {
    if call.path() != "decepticon onboard" {
        ensure_quietly(&compose_volume_presence);
    }
}

pub(super) fn ensure_quietly(presence: &dyn Fn(&str) -> VolumePresence) {
    if !config::env_exists() {
        return;
    }
    if let Ok(mut env) = config::load_env(config::env_path()) {
        // `doctor` must run with a broken file, so this is no error here.
        drop(ensure(&mut env, presence));
    }
}
