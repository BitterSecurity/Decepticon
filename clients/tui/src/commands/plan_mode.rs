//! Red is gated on the engagement's enforced machine scope. There is no
//! separate approval marker: the server enforces the scope on every tool call.

use std::fs::{File, Metadata};
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::env::Env;
use crate::error::{Error, Result};
use crate::streaming::machine_scope_targets;
use crate::{js, paths};

const SYMLINK: &str = "Refusing a symlink or non-regular scope path.";
const INVALID: &str = "plan/roe.json is not a valid scope document. Import a scope with /scope import <file> --confirm.";

fn workspace_root(env: &Env) -> Option<PathBuf> {
    env.non_empty("DECEPTICON_ENGAGEMENT")?;
    Some(
        env.non_empty("DECEPTICON_WORKSPACE_PATH")
            .unwrap_or_else(|| "/workspace".into())
            .into(),
    )
}

pub fn assert_red_approved(env: &Env) -> Result<()> {
    let root = workspace_root(env).ok_or_else(|| {
        Error::new("Red requires an engagement workspace with an authorized target.")
    })?;
    let plan = paths::normalize(&root.join("plan"));
    if !lstat(&plan)?.is_dir() {
        return Err(Error::new("Refusing a symlink or non-directory plan path."));
    }
    let mut file = open_regular(&plan.join("roe.json"))?;
    let mut bytes = Vec::new();
    // Read and parse failures share one message, as in the original.
    let read = file.read_to_end(&mut bytes).map_err(|_| INVALID);
    let roe = read
        .and_then(|_| js::parse(&String::from_utf8_lossy(&bytes)).map_err(|_| INVALID))
        .map_err(Error::new)?;
    if machine_scope_targets(&roe).is_empty() {
        return Err(Error::new(
            "The engagement scope has no enforced machine block. Create the engagement with targets, or import an updated plan/roe.json with /scope import <file> --confirm.",
        ));
    }
    Ok(())
}

fn lstat(path: &Path) -> Result<Metadata> {
    std::fs::symlink_metadata(path).map_err(|error| Error::io(&error, "lstat", &paths::text(path)))
}

/// Open first, then compare the opened file with the path itself, so a swap in
/// between cannot redirect the content that is parsed.
fn open_regular(path: &Path) -> Result<File> {
    let file = File::open(path).map_err(|error| Error::io(&error, "open", &paths::text(path)))?;
    let opened = file
        .metadata()
        .map_err(|error| Error::io(&error, "fstat", ""))?;
    if !opened.is_file() {
        return Err(Error::new("Refusing a non-regular scope path."));
    }
    let current = lstat(path)?;
    if current.is_symlink() || !same_file(&file, path, &opened, &current)? {
        return Err(Error::new(SYMLINK));
    }
    Ok(file)
}

#[cfg(unix)]
fn same_file(_: &File, _: &Path, opened: &Metadata, current: &Metadata) -> Result<bool> {
    use std::os::unix::fs::MetadataExt;
    Ok((opened.dev(), opened.ino()) == (current.dev(), current.ino()))
}

#[cfg(not(unix))]
fn same_file(file: &File, path: &Path, _: &Metadata, _: &Metadata) -> Result<bool> {
    let failed = |error: std::io::Error| Error::io(&error, "stat", &paths::text(path));
    let opened = same_file::Handle::from_file(file.try_clone().map_err(failed)?).map_err(failed)?;
    Ok(opened == same_file::Handle::from_path(path).map_err(failed)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn check(prepare: impl FnOnce(&Path)) -> std::result::Result<(), String> {
        let root = tempfile::tempdir().expect("directory");
        std::fs::create_dir(root.path().join("plan")).expect("plan");
        prepare(root.path());
        let env = Env::from_pairs([
            ("DECEPTICON_ENGAGEMENT", "test".into()),
            ("DECEPTICON_WORKSPACE_PATH", root.path().to_string_lossy()),
        ]);
        assert_red_approved(&env).map_err(|error| error.message)
    }

    fn check_scope(text: &str) -> std::result::Result<(), String> {
        check(|root| std::fs::write(root.join("plan/roe.json"), text).expect("scope"))
    }

    fn check_block(block: &Value) -> std::result::Result<(), String> {
        check_scope(&json!({ "engagement_name": "test", "machine_enforcement": block }).to_string())
    }

    fn refused(result: std::result::Result<(), String>, text: &str) {
        let message = result.expect_err("refusal");
        assert!(message.contains(text), "{message}");
    }

    #[test]
    fn refuses_red_outside_an_engagement_workspace() {
        let env = Env::from_pairs([("DECEPTICON_ENGAGEMENT", "")]);
        refused(
            assert_red_approved(&env).map_err(|error| error.message),
            "engagement workspace",
        );
    }

    #[cfg(unix)]
    #[test]
    fn refuses_a_symlinked_or_non_regular_scope_path() {
        let scope = json!({ "machine_enforcement": { "in_scope": ["example.com"] } }).to_string();
        let linked = check(|root| {
            std::fs::write(root.join("outside"), &scope).expect("scope");
            std::os::unix::fs::symlink(root.join("outside"), root.join("plan/roe.json"))
                .expect("link");
        });
        refused(linked, "non-regular scope path");
        let directory =
            check(|root| std::fs::create_dir(root.join("plan/roe.json")).expect("directory"));
        refused(directory, "Refusing a non-regular scope path.");
        let plan = check(|root| {
            std::fs::rename(root.join("plan"), root.join("real")).expect("rename");
            std::fs::write(root.join("real/roe.json"), &scope).expect("scope");
            std::os::unix::fs::symlink(root.join("real"), root.join("plan")).expect("link");
        });
        refused(plan, "Refusing a symlink or non-directory plan path.");
        refused(check(|_| {}), "ENOENT: no such file or directory, open '");
    }

    #[test]
    fn accepts_an_enforced_machine_scope() {
        assert_eq!(
            check_block(&json!({ "in_scope": ["example.com"], "out_of_scope": [] })),
            Ok(())
        );
    }

    #[test]
    fn accepts_a_legacy_dual_form_document_with_a_machine_block() {
        let target = json!([{ "target": "https://example.com", "type": "auto" }]);
        let scope = json!({
            "in_scope": target, "authorization_reference": "signed contract 123",
            "machine_enforcement": { "mode": "enforce", "in_scope": target,
                "authorized_windows": [{ "start": "2026-10-22T00:00:00Z", "end": "2026-10-29T00:00:00Z" }] },
        });
        assert_eq!(check_scope(&scope.to_string()), Ok(()));
    }

    #[test]
    fn accepts_every_legacy_mode_because_runtime_enforcement_is_unconditional() {
        for mode in ["enforce", "audit", "warn"] {
            assert_eq!(
                check_block(&json!({ "mode": mode, "in_scope": ["example.com"] })),
                Ok(())
            );
        }
    }

    #[test]
    fn refuses_a_scope_without_a_usable_machine_block() {
        let human = json!({ "in_scope": [{ "target": "https://example.com" }] });
        refused(check_scope(&human.to_string()), "no enforced machine block");
        for block in [
            json!(null),
            json!({}),
            json!({ "in_scope": "example.com" }),
            json!({ "in_scope": [] }),
            json!({ "in_scope": [null, {}, 42, "", "   "] }),
        ] {
            refused(check_block(&block), "no enforced machine block");
        }
    }

    #[test]
    fn refuses_an_unparsable_scope_document_with_a_clear_message() {
        refused(check_scope("not json"), "not a valid scope document");
    }
}
