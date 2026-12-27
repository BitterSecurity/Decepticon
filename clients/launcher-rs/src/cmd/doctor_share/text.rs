use std::fmt::{self, Display, Formatter};

use super::ShareReport;
use super::service::ShareService;

impl Display for ShareReport {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "Decepticon support report (preview; nothing saved or uploaded)"
        )?;
        writeln!(f, "Platform: {}", self.platform)?;
        writeln!(f, "Launcher: {}", self.launcher_version)?;
        writeln!(f, "Runtime: {} ({})", self.runtime, self.runtime_version)?;
        writeln!(
            f,
            "Model configuration: {}; provider response: {}",
            self.model_configuration, self.provider_response
        )?;
        for check in &self.checks {
            let status = match (check.ok, check.required) {
                (true, _) => "ok",
                (false, true) => "failed (required)",
                (false, false) => "unavailable (optional)",
            };
            writeln!(f, "{}: {status}", check.name)?;
        }
        for config in &self.config_fingerprints {
            write!(f, "{}: {}", config.name, config.status)?;
            part(f, "SHA-256", &config.sha256)?;
            writeln!(f)?;
        }
        self.services.iter().try_for_each(|service| {
            print_service(f, service)?;
            writeln!(f)
        })
    }
}

fn part(f: &mut Formatter<'_>, name: &str, value: &str) -> fmt::Result {
    if value.is_empty() {
        return Ok(());
    }
    write!(f, "; {name}: {value}")
}

fn optional(f: &mut Formatter<'_>, name: &str, value: Option<impl Display>) -> fmt::Result {
    value.map_or(Ok(()), |value| write!(f, "; {name}: {value}"))
}

fn print_service(f: &mut Formatter<'_>, service: &ShareService) -> fmt::Result {
    write!(
        f,
        "{} container: {}; health: {}",
        service.service, service.state, service.health
    )?;
    part(f, "image ID", &service.image_id)?;
    part(f, "image release", &service.image_release)?;
    if !service.image_release_match.is_empty() {
        write!(f, " ({} with launcher)", service.image_release_match)?;
    }
    part(f, "registry digest", &service.image_digest)?;
    part(f, "architecture", service.architecture)?;
    part(f, "workspace mount", service.workspace_mount)?;
    optional(f, "OOM killed", service.oom_killed)?;
    optional(f, "exit code", service.exit_code)?;
    optional(
        f,
        "configured memory limit (bytes; 0 = unset)",
        service.memory_limit_bytes,
    )
}
