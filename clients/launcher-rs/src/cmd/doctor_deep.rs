//! Checks of the running agent and the services next to it. None is required:
//! the basic checks already report a stack that is missing.

use std::time::Duration;

use super::doctor::{DoctorCheck, DoctorReport};
use crate::internal::config::{self, Env};
use crate::internal::health;
use crate::internal::platform::go::Context;

#[cfg(test)]
mod tests;

const DEEP_TIMEOUT: Duration = Duration::from_secs(15);

pub fn add_deep_runtime_checks(ctx: &Context, report: &mut DoctorReport, engagement: &str) {
    let env = match config::load_env(config::env_path()) {
        Ok(env) => env,
        Err(err) => {
            report.note(
                "runtime_deep",
                false,
                &format!("runtime diagnostics skipped: {err}"),
                "Run `decepticon onboard` and retry `decepticon doctor --deep`",
            );
            return;
        }
    };
    probe_services(&ctx.with_timeout(DEEP_TIMEOUT), &env, report);
    if !engagement.is_empty() {
        report.checks.push(DoctorCheck {
            name: "runtime_engagement".to_owned(),
            ok: true,
            detail: format!(
                "engagement {engagement} accepted; scoped KG revision and node counts are unavailable until the Quantum diagnostics port"
            ),
            ..DoctorCheck::default()
        });
    }
}

fn probe_services(ctx: &Context, env: &Env, report: &mut DoctorReport) {
    let runtime = health::diagnose_quantum_and_kg(ctx, env);
    report.note(
        "runtime_quantum",
        runtime.quantum.ok,
        &runtime.quantum.detail,
        "Start the stack with `decepticon start --no-update` and inspect `decepticon logs langgraph`",
    );
    report.note(
        "runtime_kg",
        runtime.kg.ok,
        &runtime.kg.detail,
        "Set NEO4J_PASSWORD in .env and verify Neo4j with `decepticon start --no-update`",
    );
    let skillogy = health::probe_skillogy(ctx, env);
    report.note(
        "runtime_skillogy",
        skillogy.ok,
        &skillogy.detail,
        "Check the skillogy service (`decepticon logs skillogy`); with DECEPTICON_USE_SKILLOGY off the filesystem fallback is active",
    );
    if let Some(sandbox) = health::probe_host_sandbox(ctx, env) {
        report.note(
            "runtime_sandbox",
            sandbox.ok,
            &sandbox.detail,
            "Check the host SANDBOX_URL healthz endpoint; no sandbox command is executed by this probe",
        );
    }
}
