//! Copies the threads of an earlier Python server into the Quantum server's
//! database, once and only if the user agrees. The original store is only read.

mod decline;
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
    let store = Store::locate(&ctx.home)?;
    if ctx.acked(DECLINED_ID) {
        if !decline::is_contradicted(ctx)? {
            return Ok(String::new());
        }
        if store.is_none() {
            return Err(Error::new(
                "original Python checkpoint store is unavailable; existing Quantum migration marker cannot be declined",
            ));
        }
    }
    let Some(store) = store else {
        return refuse_lost_store(ctx).map(|()| String::new());
    };
    if !ctx.is_tty {
        return Err(Error::new(
            "run decepticon migrate in an interactive terminal",
        ));
    }
    let agreed =
        (ctx.confirm)(&QUESTION).map_err(|err| err.wrap("Python checkpoint migration choice"))?;
    if !agreed {
        decline::record(ctx)?;
        let note = "Python checkpoints were not migrated. Originals stay readable.";
        return Ok(note.to_string());
    }
    copy(ctx, &store)?;
    let is_decline = |id: &str| id == DECLINED_ID || decline::is_binding(id);
    ctx.acks.replace(&[MIGRATED_ID], is_decline)?;
    let note = "Migrated and verified Python checkpoints in Postgres. Originals were not modified. Verified threads can resume.";
    Ok(note.to_string())
}

/// Keeps an older installation from opening an empty history before its user
/// has decided about the old one.
pub(super) fn require_decision(ctx: &Ctx) -> Result<()> {
    if ctx.acked(MIGRATED_ID) {
        return verify_copy(ctx);
    }
    if ctx.acked(DECLINED_ID) {
        if !decline::is_contradicted(ctx)? {
            return Ok(());
        }
        return Err(Error::new(
            "declined Python checkpoint choice conflicts with an existing Quantum migration marker; run decepticon migrate to review it",
        ));
    }
    if Store::locate(&ctx.home)?.is_none() {
        return refuse_lost_store(ctx);
    }
    Err(Error::new(
        "existing Python checkpoints need an upgrade choice; run decepticon migrate",
    ))
}

/// Without a store there is nothing to decide, unless a copy of it exists.
fn refuse_lost_store(ctx: &Ctx) -> Result<()> {
    if Target::new(ctx)?.has_state(ctx)? && has_marker(ctx)? {
        return Err(Error::new(
            "original Python checkpoint store is unavailable; existing Quantum migration marker cannot be verified",
        ));
    }
    Ok(())
}

fn has_marker(ctx: &Ctx) -> Result<bool> {
    Target::started(ctx, "cannot inspect Quantum migration marker")?.has_marker()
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
    let target = Target::started(ctx, "cannot verify migrated Quantum checkpoints")?;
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
