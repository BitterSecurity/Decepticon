//! Starts the Blue sensor stack with Docker Compose.

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};
use url::Url;

use super::process;
use crate::commands::types::CommandContext;
use crate::error::{Error, Result};
use crate::host::Host;
use crate::{js, paths};

static UP: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^up\s+(\S+)(?:\s+--logs(?:\s+|=)([^\n\r]+))?$").ok());

/// The origin of a service on this machine; anything else is refused.
pub fn parse_local_upstream(input: &str) -> Result<String> {
    let candidate = if input.contains("://") {
        input.to_owned()
    } else {
        format!("http://{input}")
    };
    let url = Url::parse(&candidate).map_err(|_| Error::type_error("Invalid URL"))?;
    let host = url.host_str().unwrap_or_default();
    let local = matches!(url.scheme(), "http" | "https")
        && ["127.0.0.1", "localhost", "[::1]"].contains(&host);
    let plain = url.username().is_empty()
        && url.password().unwrap_or_default().is_empty()
        && url.path() == "/"
        && url.query().unwrap_or_default().is_empty()
        && url.fragment().unwrap_or_default().is_empty();
    match url.port() {
        Some(port) if local && plain => Ok(format!("{}://{host}:{port}", url.scheme())),
        _ => Err(Error::new(
            "Use a local HTTP service such as 127.0.0.1:3000",
        )),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpArgs {
    pub upstream: String,
    pub log_dir: Option<String>,
}

pub fn parse_up_args(input: &str) -> Result<UpArgs> {
    let parsed = UP
        .as_ref()
        .and_then(|pattern| pattern.captures(js::trim(input)));
    let parsed = parsed
        .ok_or_else(|| Error::new("Usage: /blue up 127.0.0.1:3000 [--logs /absolute/host/logs]"))?;
    let upstream = parse_local_upstream(&parsed[1])?;
    let Some(logs) = parsed.get(2) else {
        return Ok(UpArgs {
            upstream,
            log_dir: None,
        });
    };
    let logs = js::trim(logs.as_str());
    let unquote = |quote: char| logs.strip_prefix(quote)?.strip_suffix(quote);
    let directory = unquote('"').or_else(|| unquote('\'')).unwrap_or(logs);
    if !Path::new(directory).is_absolute() || directory.contains('\0') {
        return Err(Error::new(
            "--logs needs an absolute directory path on the Docker host",
        ));
    }
    Ok(UpArgs {
        upstream,
        log_dir: Some(directory.into()),
    })
}

pub fn engagement_label(host: &Host) -> String {
    js::trim(&host.env.text("DECEPTICON_ENGAGEMENT")).into()
}

/// The Blue workspace sits outside the Red engagement workspace, so Red's file
/// tools never list the defensive configuration.
fn blue_workspace(host: &Host) -> PathBuf {
    let configured = host.env.text("DECEPTICON_BLUE_WORKSPACE");
    match js::trim(&configured) {
        "" => paths::resolve(
            &host.env.home().join(".decepticon").join("blue"),
            &format!("./{}", engagement_label(host)),
        ),
        root => root.into(),
    }
}

pub fn blue_config_path(host: &Host) -> Result<PathBuf> {
    if engagement_label(host).is_empty() {
        return Err(Error::new(
            "No active engagement: DECEPTICON_ENGAGEMENT is not set.",
        ));
    }
    Ok(paths::normalize(&blue_workspace(host).join("blue.json")))
}

/// Existence only, never validation: a broken blue.json still names the compose
/// project, so status and stop keep finding the sensor.
fn has_config(host: &Host) -> bool {
    blue_config_path(host).is_ok_and(|path| path.exists())
}

pub fn engagement_project_suffix(host: &Host) -> String {
    if has_config(host) {
        format!("-{}", engagement_label(host))
    } else {
        String::new()
    }
}

type Environment = Vec<(String, String)>;

fn compose_args(host: &Host, logs: bool, engagement: bool) -> Vec<String> {
    let setting = |name: &str, default: &str| host.env.get(name).unwrap_or_else(|| default.into());
    let mut args = vec![
        "compose".into(),
        "-f".into(),
        setting(
            "BLUE_SENSOR_COMPOSE_FILE",
            "/app/blue-sensor/compose.runtime.yaml",
        ),
    ];
    if logs {
        args.extend([
            "-f".into(),
            setting(
                "BLUE_SENSOR_LOGS_COMPOSE_FILE",
                "/app/blue-sensor/compose.logs.yaml",
            ),
        ]);
    }
    if engagement {
        let file = setting(
            "BLUE_SENSOR_ENGAGEMENT_COMPOSE_FILE",
            "/app/blue-sensor/compose.engagement.yaml",
        );
        args.extend(["-f".into(), file]);
    }
    let project = setting("DECEPTICON_COMPOSE_PROJECT", "decepticon");
    args.extend([
        "-p".into(),
        format!("{project}-blue{}", engagement_project_suffix(host)),
    ]);
    if let Some(file) = host.env.non_empty("DECEPTICON_COMPOSE_ENV_FILE") {
        args.extend(["--env-file".into(), file]);
    }
    args
}

pub async fn run_docker(args: Vec<String>, environment: &Environment) -> Result<String> {
    let output = process::run("docker", &args, environment).await?;
    if output.code == Some(0) {
        return Ok(if output.stdout.is_empty() {
            output.stderr
        } else {
            output.stdout
        });
    }
    let code = output.code_text();
    Err(Error::new(format!(
        "docker exited {code}: {}",
        js::slice_last(&output.stderr, 1200)
    )))
}

/// Compose reads the whole merged model for every subcommand, so the engagement
/// overlay's directory must always be set, not only for `up`.
pub async fn run_compose(
    host: &Host,
    args: &[&str],
    mut environment: Environment,
    logs: bool,
) -> Result<String> {
    let engagement = has_config(host);
    let directory = "BLUE_ENGAGEMENT_DIR";
    if engagement
        && !environment
            .iter()
            .any(|(name, value)| name == directory && !value.is_empty())
    {
        environment.retain(|(name, _)| name != directory);
        environment.push((directory.into(), paths::text(&blue_workspace(host))));
    }
    let mut full = compose_args(host, logs, engagement);
    full.extend(args.iter().map(|arg| (*arg).to_owned()));
    run_docker(full, &environment).await
}

/// Validation and mapping of blue.json live in the Python package.
pub async fn run_engagement_cli(host: &Host, args: Vec<String>) -> Result<String> {
    let program = host
        .env
        .get("DECEPTICON_CLI_BIN")
        .unwrap_or_else(|| "decepticon-cli".into());
    let output = process::run(&program, &args, &host.env.pairs()).await?;
    if output.code == Some(0) {
        return Ok(js::trim(&output.stdout).into());
    }
    let error = js::trim(&output.stderr);
    Err(Error::new(if error.is_empty() {
        format!(
            "{program} {} exited with {}",
            args.join(" "),
            output.code_text()
        )
    } else {
        error.into()
    }))
}

async fn engagement_environment(host: &Host) -> Result<Map<String, Value>> {
    let output = run_engagement_cli(host, vec!["blue-engagement".into(), "env".into()]).await?;
    let payload = js::parse(&output).map_err(|_| {
        Error::new(format!(
            "blue-engagement env returned unexpected output: {}",
            js::slice(&output, 0, 200)
        ))
    })?;
    match &payload["env"] {
        Value::Object(environment) => Ok(environment.clone()),
        _ => Err(Error::new(
            "blue-engagement env returned no environment mapping.",
        )),
    }
}

async fn host_gateway(host: &Host) -> Result<String> {
    let address = match host.env.get("BLUE_HOST_GATEWAY_IP") {
        Some(address) => address,
        None => {
            let args = [
                "network",
                "inspect",
                "bridge",
                "--format",
                "{{(index .IPAM.Config 0).Gateway}}",
            ];
            run_docker(args.map(String::from).to_vec(), &host.env.pairs()).await?
        }
    };
    let address = js::trim(&address);
    if address.parse::<Ipv4Addr>().is_err() {
        return Err(Error::new(
            "Cannot determine the Docker host gateway IPv4 address",
        ));
    }
    Ok(address.into())
}

/// `/blue up`: arguments win over the engagement's reviewed blue.json for this
/// run, without rewriting it.
/// What `/blue up` starts: the operator's arguments before the engagement's.
struct Sensor {
    configured: bool,
    engagement: Map<String, Value>,
    explicit: Option<UpArgs>,
    upstream: String,
    log_dir: Option<String>,
}

fn setting(engagement: &Map<String, Value>, name: &str) -> Option<String> {
    let value = engagement.get(name).filter(|value| !value.is_null());
    value.map(js::string)
}

async fn plan_sensor(host: &Host, args: &str) -> Result<Sensor> {
    let configured = has_config(host);
    let has_target = js::split_space(js::trim(args))
        .get(1)
        .is_some_and(|target| !target.is_empty());
    let explicit = has_target.then(|| parse_up_args(args)).transpose()?;
    if !configured && explicit.is_none() {
        return Err(Error::new(
            "Usage: /blue up 127.0.0.1:3000 [--logs /absolute/host/logs] — or create the engagement Blue config first: /blue engagement create --label <label> --target 127.0.0.1:3000",
        ));
    }
    let engagement = if configured {
        engagement_environment(host).await?
    } else {
        Map::new()
    };
    let (upstream, log_dir) = match &explicit {
        Some(up) => (Some(up.upstream.clone()), up.log_dir.clone()),
        None => (None, None),
    };
    let upstream = upstream
        .or_else(|| setting(&engagement, "BLUE_TARGET_UPSTREAM"))
        .filter(|value| !value.is_empty());
    let upstream = upstream.ok_or_else(|| {
        Error::new("No target upstream resolved from the engagement Blue config.")
    })?;
    let log_dir = log_dir
        .or_else(|| setting(&engagement, "BLUE_TARGET_LOG_DIR"))
        .filter(|value| !value.is_empty());
    Ok(Sensor {
        configured,
        engagement,
        explicit,
        upstream,
        log_dir,
    })
}

impl Sensor {
    fn environment(&self, host: &Host, gateway: String) -> Overlay {
        let project = host
            .env
            .get("DECEPTICON_COMPOSE_PROJECT")
            .unwrap_or_else(|| "decepticon".into());
        let mut environment = Overlay(host.env.pairs());
        for (name, value) in &self.engagement {
            environment.set(name, js::string(value));
        }
        if let Some(up) = &self.explicit {
            environment.set("BLUE_TARGET_UPSTREAM", up.upstream.clone());
        }
        if let Some(directory) = &self.log_dir {
            environment.set("BLUE_TARGET_LOG_DIR", directory.clone());
        }
        environment.set("BLUE_HOST_GATEWAY_IP", gateway);
        environment.set(
            "DECEPTICON_CORE_NETWORK",
            format!("{project}_decepticon-net"),
        );
        environment
    }
}

pub async fn blue_up(args: &str, context: &dyn CommandContext) -> Result<()> {
    let host = context.host();
    let sensor = plan_sensor(host, args).await?;
    let gateway = host_gateway(host).await?;
    let upstream = &sensor.upstream;
    let label = if sensor.configured {
        format!(" (engagement {})", engagement_label(host))
    } else {
        String::new()
    };
    context.add_system_event(&format!("Starting Blue sensor for {upstream}{label}…"));
    let environment = sensor.environment(host, gateway);
    let up = ["up", "-d", "--build", "--wait", "--wait-timeout", "600"];
    run_compose(host, &up, environment.0, sensor.log_dir.is_some()).await?;
    let id = setting(&sensor.engagement, "BLUE_TARGET_ID").filter(|id| !id.is_empty());
    let target = match id {
        Some(id) => format!("{id} ({upstream})"),
        None => upstream.clone(),
    };
    let logs = sensor
        .log_dir
        .map(|directory| format!(" and logs in {directory}"))
        .unwrap_or_default();
    context.add_system_event(&format!("Blue Cell is monitoring {target}{logs}. Send traffic to http://127.0.0.1:18080; use /blue status to inspect coverage."));
    Ok(())
}

/// Environment entries where a later value replaces an earlier one.
struct Overlay(Environment);

impl Overlay {
    fn set(&mut self, name: &str, value: String) {
        match self.0.iter_mut().find(|(known, _)| known == name) {
            Some((_, current)) => *current = value,
            None => self.0.push((name.into(), value)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::Env;

    fn host(pairs: &[(&str, &str)]) -> std::rc::Rc<Host> {
        Host::new(Env::from_pairs(pairs.iter().copied())).expect("host")
    }

    #[test]
    fn accepts_only_an_unambiguous_local_listener() {
        for (input, expected) in [
            ("127.0.0.1:3000", "http://127.0.0.1:3000"),
            ("http://localhost:8080", "http://localhost:8080"),
            ("https://[::1]:8443", "https://[::1]:8443"),
        ] {
            assert_eq!(parse_local_upstream(input), Ok(expected.into()));
        }
        for input in [
            "https://example.com:443",
            "http://192.168.1.5:8080",
            "http://127.0.0.1:3000/path",
            "http://127.0.0.1:3000?q=1",
            "http://user:pass@localhost:3000",
            "file://localhost:3000",
            "localhost",
        ] {
            assert!(parse_local_upstream(input).is_err(), "{input}");
        }
    }

    #[test]
    fn enrolls_an_absolute_log_directory() {
        let upstream = "http://127.0.0.1:3000".to_owned();
        for logs in ["--logs \"/srv/my app/logs\"", "--logs='/srv/my app/logs'"] {
            let parsed = parse_up_args(&format!("up 127.0.0.1:3000 {logs}"));
            assert_eq!(
                parsed,
                Ok(UpArgs {
                    upstream: upstream.clone(),
                    log_dir: Some("/srv/my app/logs".into())
                })
            );
        }
        let proxy_only = UpArgs {
            upstream: "http://localhost:3000".into(),
            log_dir: None,
        };
        assert_eq!(parse_up_args("up localhost:3000"), Ok(proxy_only));
        for input in [
            "up 127.0.0.1:3000 --logs relative/logs",
            "up 127.0.0.1:3000 --logs",
            "up https://public.example:3000 --logs /tmp/logs",
        ] {
            assert!(parse_up_args(input).is_err(), "{input}");
        }
    }

    #[test]
    fn keeps_the_blue_workspace_outside_the_red_workspace() {
        let engagement = ("DECEPTICON_ENGAGEMENT", "shop");
        let custom = host(&[engagement, ("DECEPTICON_BLUE_WORKSPACE", "/srv/blue-root")]);
        assert_eq!(
            blue_config_path(&custom),
            Ok("/srv/blue-root/blue.json".into())
        );
        let default = host(&[
            engagement,
            ("DECEPTICON_BLUE_WORKSPACE", ""),
            ("HOME", "/home/user"),
        ]);
        assert_eq!(
            blue_config_path(&default),
            Ok("/home/user/.decepticon/blue/shop/blue.json".into())
        );
        let none = blue_config_path(&host(&[])).expect_err("no engagement");
        assert!(none.message.contains("No active engagement"));
        let missing = host(&[
            engagement,
            ("DECEPTICON_BLUE_WORKSPACE", "/tmp/does-not-exist-blue"),
        ]);
        assert_eq!(engagement_project_suffix(&missing), "");
    }
}
