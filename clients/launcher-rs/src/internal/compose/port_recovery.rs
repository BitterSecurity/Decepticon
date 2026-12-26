use std::collections::{BTreeMap, BTreeSet};
use std::net::{Ipv4Addr, TcpListener};
use std::sync::LazyLock;

use regex::bytes::Regex;

use super::Compose;
use super::network_recovery::pattern;
use crate::internal::config::{self, Env};
use crate::internal::platform::go::{self, Error, Result};
use crate::internal::platform::gojson::{self, go_struct};
use crate::internal::ui;

/// Only bind failures on loopback TCP that the daemon reported itself. The
/// program that has the port is never stopped.
pub(super) static ALLOCATED_PORT: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?:Bind for 127\.0\.0\.1:|listen tcp 127\.0\.0\.1:)([0-9]+)(?: failed: port is already allocated|: bind: address already in use)",
    )
});

/// Service, container port and the setting for its host port.
const PUBLISHED_PORT_KEYS: [(&str, i64, &str); 6] = [
    ("litellm", 4000, "LITELLM_PORT"),
    ("postgres", 5432, "POSTGRES_PORT"),
    ("neo4j", 7474, "NEO4J_HTTP_PORT"),
    ("neo4j", 7687, "NEO4J_BOLT_PORT"),
    ("langgraph", 2024, "LANGGRAPH_PORT"),
    ("skillogy", 9100, "SKILLOGY_REST_PORT"),
];

fn port_key(service: &str, target: i64) -> Option<&'static str> {
    PUBLISHED_PORT_KEYS
        .iter()
        .find(|(name, port, _)| *name == service && *port == target)
        .map(|(_, _, key)| *key)
}

go_struct! {
    struct Binding {
        host_ip: String = "HostIP", "host_ip";
        published: String = "Published", "published";
        target: i64 = "Target", "target";
        protocol: String = "Protocol", "protocol";
    }
}

go_struct! {
    struct Service {
        ports: Vec<Binding> = "Ports", "ports";
    }
}

go_struct! {
    struct Rendered {
        services: BTreeMap<String, Service> = "Services", "services";
    }
}

impl Binding {
    fn is_loopback(&self, port: &str) -> bool {
        self.published == port && self.host_ip == "127.0.0.1" && self.protocol == "tcp"
    }
}

impl Rendered {
    /// The one setting that controls the port, and its service.
    fn owner(&self, port: &str) -> Result<(&'static str, &str)> {
        let mut owner = None;
        for (name, service) in &self.services {
            for binding in service.ports.iter().filter(|b| b.is_loopback(port)) {
                let key = port_key(name, binding.target);
                let (Some(key), None) = (key, owner) else {
                    return Err(Error::new(format!(
                        "cannot safely identify a unique configurable host port {port}"
                    )));
                };
                owner = Some((key, name.as_str()));
            }
        }
        owner.ok_or_else(|| {
            Error::new(format!(
                "host port {port} is not a launcher-managed loopback TCP binding"
            ))
        })
    }

    fn reserved(&self) -> BTreeSet<&str> {
        self.services
            .values()
            .flat_map(|service| &service.ports)
            .map(|binding| binding.published.as_str())
            .collect()
    }

    fn is_rewired(&self, service: &str, key: &str, port: &str) -> bool {
        self.services.get(service).is_some_and(|rendered| {
            rendered.ports.iter().any(|binding| {
                port_key(service, binding.target) == Some(key) && binding.is_loopback(port)
            })
        })
    }
}

fn next_port(port: &str) -> Result<u32> {
    // The pattern matched only digits, so the number can only be too large.
    port.parse::<i64>()
        .map(|number| u32::try_from(number + 1).unwrap_or(u32::MAX))
        .map_err(|_| {
            let quoted = go::quote(port);
            Error::new(format!(
                "strconv.Atoi: parsing {quoted}: value out of range"
            ))
        })
}

impl Compose {
    /// Moves a service to the next free host port. It reads the effective
    /// configuration, with overrides and shell values. Ports inside the
    /// network stay; the next `up` gives other services the new host address.
    pub(super) fn recover_allocated_port(&mut self, args: &[String], port: &str) -> Result<()> {
        let output = self
            .config_json(args)
            .map_err(|err| err.wrap("read published ports"))?;
        let rendered: Rendered =
            gojson::unmarshal(&output).map_err(|err| err.wrap("decode published ports"))?;
        let (key, service) = rendered.owner(port)?;
        let reserved = rendered.reserved();
        for candidate in next_port(port)?..=65535 {
            let value = candidate.to_string();
            let Ok(number) = u16::try_from(candidate) else {
                break;
            };
            if reserved.contains(value.as_str()) {
                continue;
            }
            // Held until the choice is saved, so that no other program gets it.
            let Ok(_listener) = TcpListener::bind((Ipv4Addr::LOCALHOST, number)) else {
                continue;
            };
            self.remap_port(args, key, service, &value)?;
            ui::info(&format!(
                "{service} port {port} is in use; using 127.0.0.1:{value} ({key} saved in .env)."
            ));
            return Ok(());
        }
        Err(Error::new(format!(
            "no available host port above {port} for {service}"
        )))
    }

    fn remap_port(&mut self, args: &[String], key: &str, service: &str, value: &str) -> Result<()> {
        let setting = format!("{key}={value}");
        // An overlay may hardcode the binding. The key has to change the
        // effective configuration before the installation is changed.
        self.extra_env.push(setting.clone());
        let changed = self.config_json(args);
        self.extra_env.pop();
        let changed = changed.map_err(|err| err.wrap("validate remapped port"))?;
        if !gojson::unmarshal::<Rendered>(&changed)?.is_rewired(service, key, value) {
            return Err(Error::new(format!(
                "{key} does not control this binding; check Compose overrides"
            )));
        }
        config::set_env_key(&self.env_file, key, value)
            .map_err(|err| err.wrap(format!("save {key}")))?;
        // Both win over a value that the launcher inherited from the shell.
        self.extra_env.push(setting);
        go::setenv(key, value);
        Ok(())
    }

    /// Puts remapped ports into settings that were loaded before the remap.
    pub fn refresh_ports(&self, env: &mut Env) {
        // Without a readable file, only the environment can name a port.
        let saved = config::load_env(&self.env_file).unwrap_or_default();
        for (_, _, key) in PUBLISHED_PORT_KEYS {
            let extra = self.extra_env.iter().rev().find_map(|entry| {
                let value = entry.strip_prefix(key)?.strip_prefix('=')?;
                Some(value.to_string())
            });
            let shell = || std::env::var_os(key).map(|value| value.to_string_lossy().into_owned());
            let value = extra.or_else(shell).or_else(|| saved.get(key).cloned());
            if let Some(value) = value {
                env.insert(key.to_string(), value);
            }
        }
    }
}
