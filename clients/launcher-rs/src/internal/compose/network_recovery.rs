use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use regex::bytes::Regex;

use super::port_recovery::ALLOCATED_PORT;
use super::{Compose, UP, strings};
use crate::internal::infracontrol::compose_project_name;
use crate::internal::platform::go::{Command, Context, Error, Result, Stream};
use crate::internal::platform::gojson::{self, RawMessage, go_struct};
use crate::internal::ui::NeutralWriter;

static MISSING_NETWORK: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?m-u)^Error response from daemon: [^\r\n]*\bnetwork ([0-9a-f]{64}) (?:not found|does not exist)\r?$",
    )
});

static ABSENT_NETWORK: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"(?m-u)^Error response from daemon: network ([0-9a-f]{64}) not found\r?$")
});

const UNSAFE_NETWORK: &str =
    "refusing recovery of a network that is not empty and managed by this Compose project";
const TOO_MUCH_OUTPUT: &str = "network recovery command output exceeded its limit";

const MAX_CONFIG: usize = 4 << 20;
const MAX_DIAGNOSTICS: usize = 64 << 10;
const MAX_PORT_RETRIES: usize = 32;

pub(super) fn pattern(text: &str) -> Regex {
    Regex::new(text).expect("the pattern is a constant")
}

fn capture(pattern: &Regex, text: &[u8]) -> Option<String> {
    let id = pattern.captures(text)?.get(1)?;
    Some(String::from_utf8_lossy(id.as_bytes()).into_owned())
}

/// Keeps the last `limit` bytes that were written.
#[derive(Debug, Default)]
pub(super) struct DiagnosticTail {
    pub(super) bytes: Vec<u8>,
    pub(super) limit: usize,
    pub(super) truncated: bool,
}

impl Write for DiagnosticTail {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.bytes.extend_from_slice(data);
        if self.bytes.len() > self.limit {
            self.truncated = true;
            self.bytes.drain(..self.bytes.len() - self.limit);
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A tail that a child's output thread fills, and its owner reads afterwards.
#[derive(Clone)]
struct SharedTail(Arc<Mutex<DiagnosticTail>>);

impl SharedTail {
    fn new(limit: usize) -> Self {
        let tail = DiagnosticTail {
            limit,
            ..DiagnosticTail::default()
        };
        Self(Arc::new(Mutex::new(tail)))
    }

    fn take(&self) -> DiagnosticTail {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn stream(&self) -> Stream {
        Stream::Writer(Box::new(self.clone()))
    }
}

impl Write for SharedTail {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let mut tail = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        tail.write(data)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Shows output to the user and keeps its end.
struct Tee {
    shown: Box<dyn Write + Send>,
    kept: SharedTail,
}

impl Write for Tee {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.shown.write_all(data)?;
        self.kept.write(data)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.shown.flush()
    }
}

go_struct! {
    #[derive(Clone)]
    struct ComposeNetwork = "compose.composeNetwork" {
        name: String = "Name", "name";
        external: bool = "External", "external";
    }
}

go_struct! {
    struct NetworkConfig {
        networks: BTreeMap<String, ComposeNetwork> = "Networks", "networks";
    }
}

go_struct! {
    struct InspectedNetwork {
        id: String = "ID", "Id";
        name: String = "Name", "Name";
        labels: BTreeMap<String, String> = "Labels", "Labels";
        containers: Option<BTreeMap<String, RawMessage>> = "Containers", "Containers";
    }
}

type Networks = BTreeMap<String, ComposeNetwork>;

/// `%w; <what>: %w`
fn also(err: &Error, what: &str, cause: &Error) -> Error {
    Error::with_kind(err.kind(), format!("{err}; {what}: {cause}"))
}

/// What one startup already repaired, which bounds its retries.
#[derive(Default)]
struct Recovery {
    networks: Option<Networks>,
    repaired: BTreeSet<String>,
    port_retries: usize,
}

impl Compose {
    pub(super) fn up_with_network_recovery(&mut self, mut args: Vec<String>) -> Result<()> {
        if self.runtime.name != "docker" {
            return self.run(&args);
        }
        let mut recovery = Recovery::default();
        loop {
            let kept = SharedTail::new(MAX_DIAGNOSTICS);
            let stderr = Tee {
                shown: Box::new(NeutralWriter::stderr()),
                kept: kept.clone(),
            };
            let result = self.run_with_stderr(&args, Stream::Writer(Box::new(stderr)));
            let Err(err) = result else {
                return Ok(());
            };
            self.recover(&mut args, &mut recovery, err, &kept.take().bytes)?;
        }
    }

    /// Succeeds only when it repaired what stopped the last attempt.
    fn recover(
        &mut self,
        args: &mut Vec<String>,
        recovery: &mut Recovery,
        err: Error,
        diagnostics: &[u8],
    ) -> Result<()> {
        let port = capture(&ALLOCATED_PORT, diagnostics);
        if let Some(port) = port.filter(|_| recovery.port_retries < MAX_PORT_RETRIES) {
            recovery.port_retries += 1;
            return self
                .recover_allocated_port(args, &port)
                .map_err(|cause| also(&err, "port recovery", &cause));
        }
        let Some(id) = capture(&MISSING_NETWORK, diagnostics) else {
            return Err(err);
        };
        if recovery.repaired.contains(&id) {
            return Err(err);
        }
        let networks = match recovery.networks.take() {
            Some(networks) => networks,
            None => self.managed_networks(args, &err)?,
        };
        if recovery.repaired.len() >= networks.len() {
            return Err(err);
        }
        self.repair_missing_network(&id, &networks)
            .map_err(|cause| also(&err, "missing-network recovery", &cause))?;
        recovery.networks = Some(networks);
        recovery.repaired.insert(id);
        if recovery.repaired.len() == 1 {
            // Services stay last, and selected profiles stay before `up`.
            args.insert(before_up(args).len() + 1, "--force-recreate".to_string());
        }
        Ok(())
    }

    /// The networks that this Compose project creates itself.
    fn managed_networks(&self, args: &[String], err: &Error) -> Result<Networks> {
        let output = self
            .config_json(args)
            .map_err(|cause| also(err, "reading Compose networks", &cause))?;
        let config: NetworkConfig = gojson::unmarshal(&output)
            .map_err(|cause| also(err, "decoding Compose networks", &cause))?;
        let mut networks = config.networks;
        networks.retain(|_, network| !network.external);
        Ok(networks)
    }

    /// The effective configuration of the profiles that `up` was called with.
    pub(super) fn config_json(&self, args: &[String]) -> Result<Vec<u8>> {
        let mut config = self.with_base(before_up(args));
        config.extend(strings(&["config", "--format", "json"]));
        let (stdout, _, result) = self.network_recovery_output(&self.runtime.bin, &config);
        result.map(|()| stdout)
    }

    fn repair_missing_network(&self, id: &str, networks: &Networks) -> Result<()> {
        let engine = |command: &str| {
            let args = strings(&["network", command, id]);
            self.network_recovery_output(self.runtime.container_bin(), &args)
        };
        let (output, diagnostics, result) = engine("inspect");
        if let Err(err) = result {
            if capture(&ABSENT_NETWORK, &diagnostics).as_deref() == Some(id) {
                return Ok(());
            }
            return Err(err.wrap(format!("inspect network {id}")));
        }
        let inspected: Vec<InspectedNetwork> =
            gojson::unmarshal(&output).map_err(|err| err.wrap("decode network inspection"))?;
        match inspected.as_slice() {
            [network] if is_stale(network, id, networks) => {}
            _ => return Err(Error::new(UNSAFE_NETWORK)),
        }
        engine("rm")
            .2
            .map_err(|err| err.wrap(format!("remove stale network {id}")))
    }

    /// Configuration can contain secrets: the output is bounded and never shown.
    fn network_recovery_output(
        &self,
        bin: &str,
        args: &[String],
    ) -> (Vec<u8>, Vec<u8>, Result<()>) {
        let env = match self.compose_env() {
            Ok(env) => env,
            Err(err) => return (Vec::new(), Vec::new(), Err(err)),
        };
        let stdout = SharedTail::new(MAX_CONFIG);
        let stderr = SharedTail::new(MAX_DIAGNOSTICS);
        let result = Command::new(bin, args)
            .env(env)
            .stdout(stdout.stream())
            .stderr(stderr.stream())
            .run(&Context::background());
        let (stdout, stderr) = (stdout.take(), stderr.take());
        if stdout.truncated || stderr.truncated {
            return (Vec::new(), Vec::new(), Err(Error::new(TOO_MUCH_OUTPUT)));
        }
        (stdout.bytes, stderr.bytes, result)
    }
}

/// The arguments that select profiles.
fn before_up(args: &[String]) -> &[String] {
    let up = args.iter().position(|arg| arg == UP);
    &args[..up.unwrap_or(args.len())]
}

/// Whether the network belongs to this project and is known to be empty.
fn is_stale(network: &InspectedNetwork, id: &str, networks: &Networks) -> bool {
    let label = |name: &str| network.labels.get(name).map_or("", String::as_str);
    let configured = networks.get(label("com.docker.compose.network"));
    let empty = network.containers.as_ref().is_some_and(BTreeMap::is_empty);
    network.id == id
        && label("com.docker.compose.project") == compose_project_name()
        && configured.is_some_and(|configured| configured.name == network.name)
        && empty
}
