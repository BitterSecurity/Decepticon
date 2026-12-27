//! `decepticon cancel`, which stops an engagement's agent and not its services.

use super::logs::langgraph_base_url;
use crate::cobra::{self, Args, Command, Failure, Invocation};
use crate::internal::config;
use crate::internal::engagement::{
    cancel_run, default_logs_client, find_active_run, resolve_thread_id,
};
use crate::internal::platform::go::Context;

pub fn command() -> Command {
    Command::new("cancel <engagement-name|thread-id>")
        .short("Cancel an engagement's active run")
        .long(
            "Cancel the active run of a (possibly background) engagement. The services
stay up — this stops the engagement's agent turn, not the stack; use
'decepticon stop' for the whole stack and 'decepticon cancel' again later
for a restarted run.

Read-only aside from the cancel itself. No active run is reported, not
treated as an error.",
        )
        .example(
            "  decepticon cancel my-engagement
  decepticon cancel 01a16679-e6af-4d09-a238-57ae6af4e79c",
        )
        .args(Args::Exact(1))
        .run(run)
}

fn run(call: &Invocation<'_>) -> Result<(), Failure> {
    // Without a readable file the API is expected on its default port.
    let env = config::load_env(config::env_path()).unwrap_or_default();
    let url = langgraph_base_url(&env);
    let client = default_logs_client();
    let ctx = Context::background();
    let name = call.args().first().map_or("", String::as_str);

    let thread = resolve_thread_id(&ctx, &client, &url, name)?;
    let Some(run) = find_active_run(&ctx, &client, &url, &thread)? else {
        cobra::print(&format!(
            "engagement {name} has no active run — nothing to cancel.\n"
        ));
        return Ok(());
    };
    cancel_run(&ctx, &client, &url, &thread, &run.run_id)
        .map_err(|err| err.wrap(format!("cancel run {}", run.run_id)))?;
    cobra::print(&format!(
        "Cancelling engagement {name} (thread {thread}, run {}, was {}).\n\
         Services are still up — 'decepticon attach' to inspect, 'decepticon stop' to shut down.\n",
        run.run_id, run.status
    ));
    Ok(())
}
