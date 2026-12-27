//! Read-only diagnostics of the installation and its services.

use std::io::Write as _;
use std::path::Path;
use std::time::Duration;

use serde::Serialize;

use super::doctor_deep::add_deep_runtime_checks;
use super::doctor_share::print_doctor_share;
use crate::cobra::{self, Args, Command, Failure, Flag, Invocation};
use crate::internal::config::{self, Env};
use crate::internal::health;
use crate::internal::infracontrol::{daemon_get, host_socket_path, is_socket};
use crate::internal::platform::go::{self, Context, Error, Result, join};
use crate::internal::platform::gojson::marshal;
use crate::internal::platform::http::{HttpClient, Request};
use crate::internal::runtime::{self, Runtime};

#[cfg(test)]
mod tests;

const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

const LONG: &str = "Run read-only diagnostics on the Decepticon installation.

It checks (in order): the selected container runtime and Compose,
configuration (.env and docker-compose.yml) and
authentication, LangGraph readiness, the opscontrol Unix socket and
daemon health, and optional blue-team monitoring endpoints.

With --deep, read-only host diagnostics also check the running
Quantum Agent protocol, Neo4j HTTP reachability, and Skillogy health.

Nothing is modified. The command exits non-zero when a required check
fails; optional checks are reported but do not affect the exit code.";

const EXAMPLE: &str = "  decepticon doctor           Run all diagnostics and print a report
  decepticon doctor --json    Print a machine-readable report for CI
  decepticon doctor --share   Preview a report suitable for sharing
  decepticon doctor --deep    Also run Quantum, KG, and Skillogy host diagnostics";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DoctorCheck {
    pub name: String,
    pub required: bool,
    pub ok: bool,
    pub detail: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub recovery: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DoctorReport {
    /// Every required check succeeded.
    pub ok: bool,
    pub checks: Vec<DoctorCheck>,
}

impl Default for DoctorReport {
    fn default() -> Self {
        Self {
            ok: true,
            checks: Vec::new(),
        }
    }
}

impl DoctorReport {
    /// The way to recover only matters for a check that failed.
    fn add(&mut self, required: bool, name: &str, ok: bool, detail: &str, recovery: &str) {
        self.checks.push(DoctorCheck {
            name: name.to_owned(),
            required,
            ok,
            detail: detail.to_owned(),
            recovery: if ok { "" } else { recovery }.to_owned(),
        });
        self.ok &= ok || !required;
    }

    pub fn require(&mut self, name: &str, ok: bool, detail: &str, recovery: &str) {
        self.add(true, name, ok, detail, recovery);
    }

    pub fn note(&mut self, name: &str, ok: bool, detail: &str, recovery: &str) {
        self.add(false, name, ok, detail, recovery);
    }
}

pub fn command() -> Command {
    Command::new("doctor")
        .short("Read-only installation and service diagnostics")
        .long(LONG)
        .example(EXAMPLE)
        .args(Args::None)
        .flag(Flag::bool("json", "Print a machine-readable report"))
        .flag(Flag::bool(
            "share",
            "Preview a redacted support report; do not save or upload it",
        ))
        .flag(Flag::bool(
            "deep",
            "Also run read-only Quantum, KG, and Skillogy host diagnostics (requires the stack)",
        ))
        .flag(Flag::string(
            "engagement",
            "",
            "Validate this engagement slug for deep diagnostics",
        ))
        .run(run)
}

fn run(call: &Invocation<'_>) -> std::result::Result<(), Failure> {
    let (engagement, deep, json) = (
        call.string("engagement"),
        call.bool("deep"),
        call.bool("json"),
    );
    let share = call.bool("share");
    check_selection(engagement, share, deep)?;
    let ctx = Context::background();
    let (mut report, runtime) = diagnose(&ctx);
    if deep {
        add_deep_runtime_checks(&ctx, &mut report, engagement);
    }
    if share {
        print_doctor_share(&ctx, &report, runtime.as_ref(), json)?;
    } else if json {
        print_json(&report).map_err(|err| err.wrap("write doctor report"))?;
    } else {
        cobra::print(&text(&report));
    }
    if report.ok {
        return Ok(());
    }
    Err(Failure::Reported)
}

fn check_selection(engagement: &str, share: bool, deep: bool) -> Result<()> {
    if share && (deep || !engagement.is_empty()) {
        return Err("--share cannot be combined with --deep or --engagement".into());
    }
    if engagement.is_empty() {
        return Ok(());
    }
    if !is_slug(engagement) {
        return Err("invalid engagement slug".into());
    }
    if !deep {
        return Err("--engagement requires --deep".into());
    }
    Ok(())
}

fn is_slug(value: &str) -> bool {
    let allowed = |c: u8| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'-');
    (3..=64).contains(&value.len())
        && value.bytes().all(allowed)
        && !value.starts_with('-')
        && !value.ends_with('-')
}

/// `json.NewEncoder(cmd.OutOrStdout()).Encode`.
pub fn print_json(value: &impl Serialize) -> Result<()> {
    print_out(&(marshal(value)? + "\n"))
}

pub fn print_out(text: &str) -> Result<()> {
    std::io::stdout()
        .write_all(text.as_bytes())
        .map_err(|err| Error::file("write", Path::new("/dev/stdout"), &err))
}

fn text(report: &DoctorReport) -> String {
    let mut text = String::new();
    for check in &report.checks {
        let status = match (check.ok, check.required) {
            (true, _) => "ok",
            (false, true) => "failed",
            (false, false) => "optional",
        };
        text.push_str(&format!("{}: {status} — {}\n", check.name, check.detail));
        if !check.recovery.is_empty() {
            text.push_str(&format!("  Recovery: {}\n", check.recovery));
        }
    }
    text
}

/// The basic checks, and the container runtime if one answers.
fn diagnose(ctx: &Context) -> (DoctorReport, Option<Runtime>) {
    let mut report = DoctorReport::default();
    let detected = runtime::detect_context(&ctx.with_timeout(PROBE_TIMEOUT));
    let detail = match &detected {
        Ok(runtime) => format!("{} container runtime responds", runtime.name),
        Err(err) => err.to_string(),
    };
    report.require(
        "runtime",
        detected.is_ok(),
        &detail,
        "Install or start Docker, Podman, or nerdctl; retry `decepticon doctor`",
    );
    let runtime = detected.ok();
    report.require(
        "compose",
        runtime
            .as_ref()
            .is_some_and(|runtime| has_compose(ctx, runtime)),
        "Selected runtime Compose response (3s timeout)",
        "Install or enable Compose for the selected container runtime",
    );
    let env = check_configuration(&mut report);
    check_langgraph(ctx, &env, &mut report);
    check_opscontrol(&mut report);
    check_monitoring(ctx, &env, &mut report);
    (report, runtime)
}

fn has_compose(ctx: &Context, runtime: &Runtime) -> bool {
    let mut args = runtime.compose_args.clone();
    args.push("version".to_owned());
    go::Command::new(&runtime.bin, &args)
        .env(runtime.apply(go::environ()))
        .wait_delay(Duration::from_secs(1))
        .run(&ctx.with_timeout(PROBE_TIMEOUT))
        .is_ok()
}

fn check_configuration(report: &mut DoctorReport) -> Env {
    let env = config::load_env(config::env_path());
    let compose_file = join(&[&*config::decepticon_home(), Path::new("docker-compose.yml")]);
    report.require(
        "config",
        env.is_ok() && go::exists(compose_file),
        "Readable configuration and Compose file presence",
        "Run `decepticon onboard` for a new install; for existing installs inspect `decepticon status` before changing configuration",
    );
    let has_auth = |env: &Env| config::validate_auth(env).is_ok();
    report.require(
        "auth",
        env.as_ref().is_ok_and(has_auth),
        "Configured authentication method (presence only; provider login validity is not tested)",
        "Run `decepticon onboard` to configure an authentication method",
    );
    env.unwrap_or_default()
}

fn check_langgraph(ctx: &Context, env: &Env, report: &mut DoctorReport) {
    let ready = health::probe_langgraph(&ctx.with_timeout(PROBE_TIMEOUT), env);
    let detail = match &ready {
        Ok(()) => "Host LangGraph HTTP and decepticon assistant ready".to_owned(),
        Err(err) => err.to_string(),
    };
    report.require(
        "langgraph",
        ready.is_ok(),
        &detail,
        "Inspect LANGGRAPH_PORT and published ports; compare host connectivity with container health using `decepticon logs langgraph`; retry `decepticon start --no-update`",
    );
}

fn check_opscontrol(report: &mut DoctorReport) {
    let socket = host_socket_path();
    report.note(
        "opscontrol_socket",
        is_socket(&socket),
        "Opscontrol Unix socket presence",
        "Run `decepticon infracontrol status`; start with `decepticon start --no-update`",
    );
    let answer = daemon_get(&socket, "/v1/health", PROBE_TIMEOUT);
    report.note(
        "opscontrol",
        answer.is_ok_and(|(status, _)| (200..300).contains(&status)),
        "Opscontrol daemon health response",
        "Run `decepticon infracontrol status`; inspect `decepticon logs`",
    );
}

fn check_monitoring(ctx: &Context, env: &Env, report: &mut DoctorReport) {
    let client = HttpClient::new(PROBE_TIMEOUT).without_redirects();
    for (name, key, fallback) in [
        ("blue_sensor", "BLUE_SENSOR_URL", "http://127.0.0.1:18081"),
        ("blue_monitor", "BLUE_MONITOR_URL", "http://127.0.0.1:18085"),
    ] {
        let endpoint = config::get(env, key, fallback);
        report.note(
            name,
            answers_with_success(ctx, &client, &format!("{endpoint}/metrics")),
            "Configured host endpoint health response",
            &format!(
                "Run `decepticon logs`; configure a host-reachable {key} and retry `decepticon doctor`"
            ),
        );
    }
}

fn answers_with_success(ctx: &Context, client: &HttpClient, endpoint: &str) -> bool {
    client
        .send(ctx, &Request::get(endpoint), 0)
        .is_ok_and(|response| (200..300).contains(&response.status))
}
