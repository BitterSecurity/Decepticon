//! `decepticon migrate`, which moves the threads of an earlier Python server.

use super::version;
use crate::cobra::{self, Args, Command, Failure, Invocation};
use crate::internal::{config, migrate};

pub fn command() -> Command {
    Command::new("migrate")
        .short("Move an existing Python checkpoint store to the Quantum runtime")
        .long("Review a one-time migration of existing Python LangGraph checkpoints into Quantum Postgres. The original store stays unchanged. Run this before starting an upgraded installation.")
        .example("  decepticon migrate")
        .args(Args::None)
        .run(run)
}

fn run(_: &Invocation<'_>) -> Result<(), Failure> {
    let mut env = config::load_env(config::env_path()).map_err(|err| err.wrap("load config"))?;
    let version = version();
    let version = version.strip_prefix('v').unwrap_or(&version);
    env.insert("DECEPTICON_VERSION".into(), version.into());
    let note = migrate::migrate_checkpoints(&mut env)?;
    if !note.is_empty() {
        cobra::print(&format!("{note}\n"));
    }
    Ok(())
}
