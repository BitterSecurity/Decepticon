//! Asks once whether to copy the threads of an earlier Python server into the
//! Quantum server's database. The original store is only read.

mod store;
mod target;
#[cfg(test)]
mod tests;

use std::path::PathBuf;

use super::Ctx;
use crate::internal::platform::go::{self, Command, Context, Error, Result};
use crate::internal::runtime;
use crate::internal::ui::Question;
use store::Store;

pub(super) const MIGRATED_ID: &str = "python-checkpoint-migrate-2026-12";
pub(super) const DECLINED_ID: &str = "python-checkpoint-migrate-declined-2026-12";
const PROGRAM: &str = "python_checkpoint_migrate";
const PROGRAM_ENV: &str = "PYTHON_CHECKPOINT_MIGRATE";

const QUESTION: Question<'_> = Question {
    title: "Migrate existing Python checkpoint data automatically?",
    description: "Yes copies readable idle threads into Quantum Postgres and leaves the original store unchanged. Resume stays unsupported.\n\nNo starts without those threads. The original store stays readable and exportable.",
    affirmative: "Yes, migrate",
    negative: "No, start fresh",
};

/// Runs on every start, so that an installation without a store is not recorded
/// as answered.
pub(super) fn apply_consent(ctx: &mut Ctx) -> Result<String> {
    if ctx.acked(MIGRATED_ID) || ctx.acked(DECLINED_ID) {
        return Ok(String::new());
    }
    let Some(store) = Store::locate(&ctx.home).filter(|_| ctx.is_tty) else {
        return Ok(String::new());
    };
    if let Err(missing) = program() {
        return Ok(missing.to_string());
    }
    let note = match (ctx.confirm)(&QUESTION) {
        // An aborted question is no answer and comes again.
        None => "",
        Some(false) => {
            ctx.ack(DECLINED_ID)?;
            "Python checkpoints were not migrated. Originals stay readable."
        }
        Some(true) => {
            migrate(ctx, store)?;
            ctx.ack(MIGRATED_ID)?;
            "Migrated Python checkpoints into Postgres. Originals were not modified. Resume remains unsupported."
        }
    };
    Ok(note.to_string())
}

fn migrate(ctx: &Ctx, store: Store) -> Result<()> {
    let source = store.into_directory(&ctx.home)?;
    let program = program()?;
    let target = target::prepare(ctx)?;
    let args = [
        "migrate",
        &source.to_string_lossy(),
        target.database.as_str(),
    ];
    // Away from the store, which must not become the program's own state.
    let output = Command::new(program.to_string_lossy(), &args)
        .dir(std::env::temp_dir())
        .combined_output(&Context::background());
    let result = output.result.and_then(|()| {
        let message = "python checkpoint source disappeared during migrate";
        let kept = store::is_store(&source);
        kept.then_some(()).ok_or_else(|| Error::new(message))
    });
    let Err(failure) = result else {
        return Ok(());
    };
    let mut message = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if message.is_empty() {
        message = failure.to_string();
    }
    if let Err(failure) = target.roll_back() {
        message += &format!("; rollback: {failure}");
    }
    Err(Error::new(format!("{PROGRAM}: {message}")))
}

fn program() -> Result<PathBuf> {
    let named = go::getenv(PROGRAM_ENV);
    let named = named.trim();
    let beside = || {
        let launcher = go::executable().ok()?;
        Some(launcher.parent()?.join(PROGRAM)).filter(|path| go::exists(path))
    };
    let found = if named.is_empty() {
        go::look_path(PROGRAM).ok().or_else(beside)
    } else {
        Some(PathBuf::from(named)).filter(|path| go::exists(path))
    };
    found.ok_or_else(|| {
        Error::new(format!(
            "{PROGRAM} is not installed; originals were left unchanged"
        ))
    })
}

/// The container engine, if one is usable.
fn engine() -> Option<String> {
    let runtime = runtime::detect().ok()?;
    Some(runtime.container_bin().to_string())
}
