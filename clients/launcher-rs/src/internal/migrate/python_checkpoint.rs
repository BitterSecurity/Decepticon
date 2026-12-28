//! Copies the threads of an earlier Python server into the Quantum server's
//! database, once and only if the user agrees. The original store is only read.

mod helper;
mod mounts;
mod postgres;
mod store;
mod target;
#[cfg(test)]
mod tests;

use super::Ctx;
use crate::internal::platform::go::{Error, Result};
use crate::internal::runtime;
use crate::internal::ui::Question;
use helper::Action;
use store::Store;
use target::Target;

pub(super) const MIGRATED_ID: &str = "python-checkpoint-migrate-2026-12";
pub(super) const DECLINED_ID: &str = "python-checkpoint-migrate-declined-2026-12";

const QUESTION: Question<'_> = Question {
    title: "Migrate existing Python checkpoint data?",
    description: "Yes copies verified idle threads into Quantum Postgres and leaves the original store unchanged. Unsupported histories are refused before copying.\n\nNo starts without those threads. The original store stays readable and exportable.",
    affirmative: "Yes, migrate",
    negative: "No, start fresh",
};

/// Asks, copies and records the answer. Returns a note for the user.
pub(super) fn migrate(ctx: &mut Ctx) -> Result<String> {
    if ctx.acked(MIGRATED_ID) {
        return verify_copy(ctx).map(|()| String::new());
    }
    if ctx.acked(DECLINED_ID) {
        return Ok(String::new());
    }
    let Some(store) = Store::locate(&ctx.home)? else {
        return Ok(String::new());
    };
    if !ctx.is_tty {
        return Err(Error::new(
            "run decepticon migrate in an interactive terminal",
        ));
    }
    let agreed =
        (ctx.confirm)(&QUESTION).map_err(|err| err.wrap("Python checkpoint migration choice"))?;
    if !agreed {
        ctx.ack(DECLINED_ID)?;
        let note = "Python checkpoints were not migrated. Originals stay readable.";
        return Ok(note.to_string());
    }
    copy(ctx, &store)?;
    ctx.ack(MIGRATED_ID)?;
    let note = "Migrated and verified Python checkpoints in Postgres. Originals were not modified. Verified threads can resume.";
    Ok(note.to_string())
}

/// Keeps an older installation from opening an empty history before its user
/// has decided about the old one.
pub(super) fn require_decision(ctx: &Ctx) -> Result<()> {
    if ctx.acked(MIGRATED_ID) {
        return verify_copy(ctx);
    }
    if ctx.acked(DECLINED_ID) || Store::locate(&ctx.home)?.is_none() {
        return Ok(());
    }
    Err(Error::new(
        "existing Python checkpoints need an upgrade choice; run decepticon migrate",
    ))
}

/// A recorded copy only counts while it still matches the original.
fn verify_copy(ctx: &Ctx) -> Result<()> {
    let store = Store::locate(&ctx.home)
        .map_err(|err| err.wrap("cannot verify original Python checkpoints"))?
        .ok_or_else(|| {
            Error::new("original Python checkpoint store is unavailable; migrated acknowledgment is not sufficient")
        })?;
    let source = helper::source(&store)?;
    mounts::refuse_running(&store)?;
    let ready = |target: Target| target.start_postgres(ctx).map(|()| target);
    let target = Target::new(ctx)
        .and_then(ready)
        .map_err(|err| err.wrap("cannot verify migrated Quantum checkpoints"))?;
    let output = helper::command(ctx, Action::Verify, &source, &target)?;
    output.map_err(|failed| {
        Error::new(format!(
            "migrated Quantum checkpoint verification failed: {failed}"
        ))
    })
}

fn copy(ctx: &Ctx, store: &Store) -> Result<()> {
    let source = helper::source(store)?;
    mounts::refuse_running(store)?;
    let target = Target::new(ctx)?;
    target.start_postgres(ctx)?;
    if target.exists()? {
        // An earlier copy may have ended before its answer was recorded.
        let output = helper::command(ctx, Action::Verify, &source, &target)?;
        return output.map_err(|failed| {
            Error::new(format!(
                "existing Quantum target cannot be verified; preserve it and the original Python store: {failed}"
            ))
        });
    }
    target.create()?;
    let failure = match helper::command(ctx, Action::Migrate, &source, &target) {
        Err(err) => err.to_string(),
        Ok(Err(failed)) => failed.message(),
        Ok(Ok(())) => match source.is_present() {
            Ok(true) => return Ok(()),
            Ok(false) => "python checkpoint source disappeared during migrate".to_string(),
            Err(err) => err
                .wrap("check Python checkpoint source after migrate")
                .to_string(),
        },
    };
    Err(Error::new(format!("{}: {failure}", helper::PROGRAM)))
}

/// The container engine, if one is usable.
fn engine() -> Option<String> {
    let runtime = runtime::detect().ok()?;
    Some(runtime.container_bin().to_string())
}
