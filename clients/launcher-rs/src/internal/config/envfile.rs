//! Changes to `.env` files that keep the user's own lines byte for byte.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};

use super::{ENV_TEMPLATE, Env, active_setting, parse_env_line, write_private_file};
use crate::internal::platform::go::{self, Error, Result};

/// Writes `values` into the built-in template.
pub fn write_env_from_embed(output: impl AsRef<Path>, values: &Env) -> Result<()> {
    write_env_from_template(ENV_TEMPLATE.as_bytes(), output.as_ref(), values)
}

/// Writes `values` into a template file.
pub fn write_env(template: impl AsRef<Path>, output: impl AsRef<Path>, values: &Env) -> Result<()> {
    let template = go::read_file(template).map_err(|err| err.wrap("read template"))?;
    write_env_from_template(&template, output.as_ref(), values)
}

fn write_env_from_template(template: &[u8], output: &Path, values: &Env) -> Result<()> {
    let data = replace_settings(template, values, |line| {
        // `# KEY=value` offers a setting that a value switches on.
        let line = line.trim();
        parse_env_line(line.strip_prefix('#').unwrap_or(line).trim())
    });
    let dir = output
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    go::mkdir_all(dir, 0o755).map_err(|err| err.wrap("create directory"))?;
    write_private_file(output, &data)
}

/// Rewrites the lines whose key is in `values` and appends the values that no
/// line took.
fn replace_settings(
    data: &[u8],
    values: &Env,
    parse: impl for<'a> Fn(&'a str) -> Option<(&'a str, &'a str)>,
) -> Vec<u8> {
    let mut written = BTreeSet::new();
    let mut lines: Vec<Cow<'_, [u8]>> = Vec::new();
    for raw in data.split(|byte| *byte == b'\n') {
        let line = String::from_utf8_lossy(raw);
        let setting = parse(&line).and_then(|(key, _)| values.get_key_value(key));
        lines.push(match setting {
            Some((key, value)) => {
                written.insert(key);
                format!("{key}={value}").into_bytes().into()
            }
            None => raw.into(),
        });
    }
    for (key, value) in values {
        if !written.contains(key) {
            lines.push(format!("{key}={value}").into_bytes().into());
        }
    }
    lines.join(&b'\n')
}

/// Adds `KEY=value` to an existing file unless the key is already set.
pub fn append_env_line(path: impl AsRef<Path>, key: &str, value: &str) -> Result<()> {
    let path = path.as_ref();
    if let Ok(existing) = std::fs::read(path) {
        let existing = String::from_utf8_lossy(&existing);
        let mut settings = existing
            .split('\n')
            .filter_map(|line| parse_env_line(line.trim()));
        if settings.any(|(present, _)| present == key) {
            return Ok(());
        }
    }
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .map_err(|err| Error::file("open", path, &err))?;
    file.write_all(format!("\n{key}={value}\n").as_bytes())
        .map_err(|err| Error::file("write", path, &err))
}

/// Gives an existing installation the settings that a newer template sets and
/// its own `.env` lacks, and returns their names. Existing values never
/// change, optional (commented) template lines are not added, and the first
/// change leaves a `.env.bak` of the original.
pub fn backfill_env_from_embed(path: impl AsRef<Path>) -> Result<Vec<String>> {
    let path = path.as_ref();
    let Some(data) = read_if_present(path)? else {
        return Ok(Vec::new());
    };
    let current = String::from_utf8_lossy(&data);
    let mut known: BTreeSet<&str> = current
        .split('\n')
        .filter_map(active_setting)
        .map(|(key, _)| key)
        .collect();
    let missing: Vec<(&str, &str)> = ENV_TEMPLATE
        .split('\n')
        .filter_map(|line| Some((active_setting(line)?.0, line.trim())))
        .filter(|(key, _)| known.insert(key))
        .collect();
    if missing.is_empty() {
        return Ok(Vec::new());
    }
    back_up_once(path, &data)?;
    let mut updated = data.clone();
    if !updated.is_empty() && !updated.ends_with(b"\n") {
        updated.push(b'\n');
    }
    updated.extend_from_slice(
        b"\n# --- Backfilled by `decepticon start` (new keys from this release) ---\n",
    );
    for (_, line) in &missing {
        updated.extend_from_slice(line.as_bytes());
        updated.push(b'\n');
    }
    go::write_file(path, &updated, 0o600)?;
    Ok(missing.iter().map(|(key, _)| key.to_string()).collect())
}

/// Sets one value, in place when the key is present and at the end otherwise.
pub fn set_env_key(path: impl AsRef<Path>, key: &str, value: &str) -> Result<()> {
    set_env_keys(path, &Env::from([(key.to_string(), value.to_string())]))
}

/// Sets several values in one private, atomic write: an interrupted credential
/// change must not leave only some of the new passwords behind.
pub fn set_env_keys(path: impl AsRef<Path>, values: &Env) -> Result<()> {
    let path = path.as_ref();
    let data = go::read_file(path)?;
    write_private_file(path, &replace_settings(&data, values, active_setting))
}

/// Turns an active `COMPOSE_PROFILES=` line from v1.1.7 or earlier into a
/// comment that keeps its value, and says whether it changed anything.
///
/// Since ADR-0006 the opscontrol daemon starts specialist workloads on demand;
/// a stale active line would start all of them with every `decepticon start`.
pub fn migrate_active_compose_profiles(path: impl AsRef<Path>) -> Result<bool> {
    const NOTE: &str =
        "# [v1.1.8 ADR-0006 migration] specialist workloads now spawn via ops_start; was: ";
    let path = path.as_ref();
    let Some(data) = read_if_present(path)? else {
        return Ok(false);
    };
    let mut rewritten = false;
    let mut lines: Vec<Cow<'_, [u8]>> = Vec::new();
    for raw in data.split(|byte| *byte == b'\n') {
        let line = String::from_utf8_lossy(raw);
        if active_setting(&line).is_some_and(|(key, _)| key == "COMPOSE_PROFILES") {
            lines.push([NOTE.as_bytes(), raw].concat().into());
            rewritten = true;
        } else {
            lines.push(raw.into());
        }
    }
    if !rewritten {
        return Ok(false);
    }
    back_up_once(path, &data)?;
    go::write_file(path, &lines.join(&b'\n'), 0o600)?;
    Ok(true)
}

fn read_if_present(path: &Path) -> Result<Option<Vec<u8>>> {
    match go::read_file(path) {
        Ok(data) => Ok(Some(data)),
        Err(err) if err.is_not_found() => Ok(None),
        Err(err) => Err(err),
    }
}

/// Keeps the first original: a later change must not replace it.
fn back_up_once(path: &Path, data: &[u8]) -> Result<()> {
    let mut backup = path.as_os_str().to_os_string();
    backup.push(".bak");
    let backup = PathBuf::from(backup);
    match std::fs::metadata(&backup) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            go::write_file(&backup, data, 0o600)
                .map_err(|err| err.wrap(format!("write backup {}", backup.display())))
        }
        _ => Ok(()),
    }
}
