//! `/scope import`: install an operator-provided scope once.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;

use super::roe::{MAX_ROE_BYTES, validate_roe};
use super::types::{Command, CommandContext};
use crate::error::{Error, Result};
use crate::{js, paths};

const USAGE: &str = "Usage: /scope import <file> --confirm";
static IMPORT: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^import\s+([^\n\r]+?)\s+--confirm$").ok());

pub const SCOPE: Command = Command {
    name: "scope",
    description: "Import an operator-provided engagement scope (create-only)",
    aliases: &[],
    argument_hint: Some("import <file> --confirm"),
    is_hidden: false,
    complete: None,
    execute: |args, context| {
        Box::pin(async move {
            match import(js::trim(&args), &*context).await {
                Ok(true) => {
                    context.add_system_event(
                        "Scope imported to plan/roe.json. Red enforces this scope.",
                    );
                }
                Ok(false) => {}
                Err(error) => context.add_system_event(&error.message),
            }
        })
    },
};

async fn import(args: &str, context: &dyn CommandContext) -> Result<bool> {
    let host = context.host();
    let parsed = IMPORT.as_ref().and_then(|pattern| pattern.captures(args));
    let requested = parsed.ok_or_else(|| Error::new(USAGE))?[1].to_owned();
    if host.env.non_empty("DECEPTICON_ENGAGEMENT").is_none() {
        return Err(Error::new("Scope import requires an engagement workspace."));
    }
    let root: PathBuf = host
        .env
        .non_empty("DECEPTICON_WORKSPACE_PATH")
        .unwrap_or_else(|| "/workspace".into())
        .into();
    let raw = read_candidate(&paths::resolve(&root, &requested))?;
    validate_roe(host, &raw).await?;
    let installed = context.mutate_workspace(Box::new(move || {
        Box::pin(async move { install(&root, &raw) })
    }));
    Ok(installed.await)
}

/// Read at most the size limit plus one byte, which validation then refuses.
fn read_candidate(path: &Path) -> Result<Vec<u8>> {
    let file = File::open(path).map_err(|error| Error::io(&error, "open", &paths::text(path)))?;
    let info = file
        .metadata()
        .map_err(|error| Error::io(&error, "fstat", ""))?;
    if !info.is_file() || info.len() > MAX_ROE_BYTES as u64 {
        return Err(Error::new(
            "Scope must be a regular file no larger than 1 MiB.",
        ));
    }
    let mut raw = Vec::new();
    file.take(MAX_ROE_BYTES as u64 + 1)
        .read_to_end(&mut raw)
        .map_err(|error| Error::io(&error, "read", ""))?;
    Ok(raw)
}

fn refuse_existing(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Err(Error::new(
            "Scope already exists. Import will not replace plan/roe.json.",
        )),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(Error::io(&error, "lstat", &paths::text(path))),
    }
}

/// Write a private file next to the destination, then link it, which fails when
/// the destination appeared in the meantime.
fn install(root: &Path, raw: &[u8]) -> Result<()> {
    let plan = root.join("plan");
    let shown = paths::text(&plan);
    std::fs::create_dir_all(&plan).map_err(|error| Error::io(&error, "mkdir", &shown))?;
    let info =
        std::fs::symlink_metadata(&plan).map_err(|error| Error::io(&error, "lstat", &shown))?;
    if !info.is_dir() {
        return Err(Error::new("Refusing a symlink or non-directory plan path."));
    }
    let destination = plan.join("roe.json");
    refuse_existing(&destination)?;
    let temporary = plan.join(format!(".roe-import-{}", uuid::Uuid::new_v4()));
    let output = create_private(&temporary)
        .map_err(|error| Error::io(&error, "open", &paths::text(&temporary)))?;
    let linked = publish(output, raw, &temporary, &destination);
    std::fs::remove_file(&temporary)
        .map_err(|error| Error::io(&error, "unlink", &paths::text(&temporary)))?;
    linked
}

fn create_private(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

fn publish(mut output: File, raw: &[u8], temporary: &Path, destination: &Path) -> Result<()> {
    output
        .write_all(raw)
        .map_err(|error| Error::io(&error, "write", ""))?;
    output
        .sync_all()
        .map_err(|error| Error::io(&error, "fsync", ""))?;
    std::fs::hard_link(temporary, destination)
        .map_err(|error| Error::io(&error, "link", &paths::text(temporary)))
}
