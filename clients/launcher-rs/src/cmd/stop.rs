use super::infracontrol;
use crate::cobra::{Command, Failure, Invocation};
use crate::internal::compose::Compose;
use crate::internal::ui;

const LONG: &str = "Stop every Decepticon service, including the opscontrol daemon.

Stops and removes all Compose containers across every workload
profile, then tears down the opscontrol daemon. Conversations and
workspace data are kept; only the running services are stopped.";

pub fn command() -> Command {
    Command::new("stop")
        .short("Stop all Decepticon services")
        .long(LONG)
        .example("  decepticon stop    Stop all Decepticon services and the daemon")
        .run(run)
}

fn run(_call: &Invocation<'_>) -> Result<(), Failure> {
    let compose = Compose::new();
    ui::info("Stopping Decepticon services...");
    compose.remove_orphaned_cli();
    compose.clean_scratch();
    compose.down()?;
    // After Compose, so that the daemon's workloads are already gone.
    if let Err(err) = infracontrol::stop() {
        ui::warning(&format!("infracontrol stop: {err}"));
    }
    ui::success("All services stopped");
    Ok(())
}
