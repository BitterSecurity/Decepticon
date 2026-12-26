//! Upgrades of the settings in an existing `.env`.

use std::collections::BTreeSet;

use super::Ctx;
use crate::internal::config;
use crate::internal::platform::go::{self, Result};

/// How many added settings the note names.
const SHOWN: usize = 8;

pub(super) fn apply_env_backfill(ctx: &mut Ctx) -> Result<String> {
    let added = config::backfill_env_from_embed(&ctx.env_path)?;
    if added.is_empty() {
        return Ok(String::new());
    }
    // This start should already see the new settings.
    if let Ok(reloaded) = config::load_env(&ctx.env_path) {
        for (key, value) in reloaded {
            ctx.env.entry(key).or_insert(value);
        }
    }
    let shown = added[..added.len().min(SHOWN)].join(", ");
    let suffix = match added.len() {
        count if count > SHOWN => format!(", +{} more", count - SHOWN),
        _ => String::new(),
    };
    Ok(format!(
        "Added {} new config key(s) to .env: {shown}{suffix} (backup at {}.bak)",
        added.len(),
        ctx.env_path.display()
    ))
}

type Setting = (&'static str, &'static str);

/// Values that older templates shipped as active settings. Each group counts
/// only while its first setting, the model, still has the stock value.
const STOCK_GROUPS: [[Setting; 3]; 2] = [
    [
        ("LMSTUDIO_MODEL", "your-lmstudio-model-here"),
        ("LMSTUDIO_API_BASE", "http://host.docker.internal:1234/v1"),
        ("LMSTUDIO_API_KEY", "lm-studio"),
    ],
    [
        ("CUSTOM_OPENAI_MODEL", "your-custom-openai-model-here"),
        ("CUSTOM_OPENAI_API_BASE", "your-custom-openai-base-here"),
        ("CUSTOM_OPENAI_API_KEY", "your-custom-openai-key-here"),
    ],
];

fn stock_settings(ctx: &Ctx) -> BTreeSet<Setting> {
    let unchanged = |(key, value): &Setting| ctx.env.get(*key).is_some_and(|v| v == value);
    STOCK_GROUPS
        .iter()
        .filter(|group| unchanged(&group[0]))
        .flatten()
        .filter(|setting| unchanged(setting))
        .copied()
        .collect()
}

/// The key of a line that still holds a stock value, and the line as a comment.
fn neutralized(line: &[u8], stock: &BTreeSet<Setting>) -> Option<(&'static str, String)> {
    let line = std::str::from_utf8(line).ok()?.trim();
    let (key, value) = line.split_once('=')?;
    let value = value.trim().trim_matches(['"', '\'']);
    let key = key.trim();
    let (key, _) = stock.iter().find(|setting| **setting == (key, value))?;
    let comment = format!(
        "# {line}  # neutralized: stock placeholder, run `decepticon onboard` to configure"
    );
    Some((key, comment))
}

/// Comments out settings that the user never chose, so that `.env` does not
/// claim a provider. Any value that the user changed stays.
pub(super) fn apply_neutralize_stock_local_placeholders(ctx: &mut Ctx) -> Result<String> {
    let data = match go::read_file(&ctx.env_path) {
        Ok(data) => data,
        Err(err) if err.is_not_found() => return Ok(String::new()),
        Err(err) => return Err(err),
    };
    let stock = stock_settings(ctx);
    let mut changed = Vec::new();
    let mut lines: Vec<Vec<u8>> = Vec::new();
    for line in data.split(|&byte| byte == b'\n') {
        if let Some((key, comment)) = neutralized(line, &stock) {
            changed.push(key);
            lines.push(comment.into_bytes());
        } else {
            lines.push(line.to_vec());
        }
    }
    if changed.is_empty() {
        return Ok(String::new());
    }
    for key in &changed {
        ctx.env.remove(*key);
    }
    let backup = format!("{}.pre-placeholder-migration.bak", ctx.env_path.display());
    if !go::exists(&backup) {
        go::write_file(&backup, &data, 0o600)
            .map_err(|err| err.wrap(format!("write backup {backup}")))?;
    }
    go::write_file(&ctx.env_path, &lines.join(&b'\n'), 0o600)?;
    Ok(format!(
        "Neutralized {} stock placeholder line(s) in .env ({}); backup at {backup}. Run `decepticon onboard` to configure a provider.",
        changed.len(),
        changed.join(", ")
    ))
}
