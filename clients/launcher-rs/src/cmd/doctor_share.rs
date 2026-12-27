//! A report that is safe to send to support. It never has the free text of the
//! detailed report: only the fields of the types here leave the machine, and
//! their values come from fixed lists or patterns.

use serde::Serialize;

use super::doctor::{DoctorReport, print_json, print_out};
use crate::internal::platform::go::{Context, Result};
use crate::internal::platform::{goarch, goos};
use crate::internal::runtime::Runtime;

mod fingerprint;
mod service;
#[cfg(test)]
mod tests;
mod text;

use fingerprint::{ConfigFingerprint, fingerprint_config};
use service::ShareService;

const UNKNOWN: &str = "unknown";
const SERVICES: [&str; 5] = [
    "langgraph",
    "litellm",
    "cli",
    "sandbox",
    "time-window-resumer",
];

const SHARED_CHECKS: [&str; 9] = [
    "runtime",
    "compose",
    "config",
    "auth",
    "langgraph",
    "opscontrol_socket",
    "opscontrol",
    "blue_sensor",
    "blue_monitor",
];

#[derive(Debug, Serialize)]
struct ShareCheck {
    name: &'static str,
    required: bool,
    ok: bool,
}

#[derive(Debug, Serialize)]
struct ShareReport {
    schema_version: u32,
    ok: bool,
    platform: String,
    launcher_version: String,
    runtime: &'static str,
    runtime_version: String,
    model_configuration: &'static str,
    provider_response: &'static str,
    checks: Vec<ShareCheck>,
    config_fingerprints: [ConfigFingerprint; 2],
    services: Vec<ShareService>,
}

pub fn print_doctor_share(
    ctx: &Context,
    report: &DoctorReport,
    runtime: Option<&Runtime>,
    json: bool,
) -> Result<()> {
    let share = collect(ctx, report, runtime, &super::version());
    if json {
        return print_json(&share);
    }
    print_out(&share.to_string())
}

fn collect(
    ctx: &Context,
    report: &DoctorReport,
    runtime: Option<&Runtime>,
    version: &str,
) -> ShareReport {
    let name = runtime.and_then(|runtime| known(&runtime.name, &["docker", "podman", "nerdctl"]));
    let runtime_version = runtime.filter(|_| name.is_some()).map(|r| &*r.version);
    let auth = report.checks.iter().rfind(|check| check.name == "auth");
    let checks = report.checks.iter().filter_map(|check| {
        Some(ShareCheck {
            name: known(&check.name, &SHARED_CHECKS)?,
            required: check.required,
            ok: check.ok,
        })
    });
    ShareReport {
        schema_version: 1,
        ok: report.ok,
        platform: format!("{}/{}", goos(), goarch()),
        launcher_version: share_version(version).to_owned(),
        runtime: name.unwrap_or(UNKNOWN),
        runtime_version: share_version(runtime_version.unwrap_or_default()).to_owned(),
        model_configuration: match auth {
            None => UNKNOWN,
            Some(check) if check.ok => "present",
            Some(_) => "missing_or_invalid",
        },
        provider_response: "not_tested",
        checks: checks.collect(),
        config_fingerprints: [
            fingerprint_config("docker-compose.yml"),
            fingerprint_config("config/litellm.yaml"),
        ],
        services: service::inspect_all(ctx, runtime, version),
    }
}

/// The entry of `allowed` that equals `value`. The caller gets our text and
/// never the text it was given.
fn known(value: &str, allowed: &[&'static str]) -> Option<&'static str> {
    allowed.iter().find(|name| **name == value).copied()
}

/// A release number, or `unknown` for anything else.
fn share_version(value: &str) -> &str {
    let number =
        |part: &str| (1..=6).contains(&part.len()) && part.bytes().all(|c| c.is_ascii_digit());
    let release = value.strip_prefix('v').unwrap_or(value);
    let (release, candidate) = match release.split_once("-rc.") {
        Some((release, candidate)) => (release, Some(candidate)),
        None => (release, None),
    };
    let valid = release.split('.').count() == 3
        && release.split('.').all(number)
        && candidate.is_none_or(number);
    if valid { value } else { UNKNOWN }
}
