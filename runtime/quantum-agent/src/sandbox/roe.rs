//! Deterministic RoE to OpenShell policy compilation, recorded from Python.

use std::collections::{BTreeSet, HashMap};
use std::net::IpAddr;
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;

use data_encoding::BASE32_NOPAD;
use ipnet::IpNet;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use url::Url;

use crate::engagement::bound_engagement;
pub(crate) use crate::roe::matches_domain_glob;
use crate::roe::{MachineEnforcement, parse_address, parse_network};

const DEFAULT_PORTS: &[u16] = &[80, 443, 8000, 8080, 8443];
const FORBIDDEN_METADATA: &[&str] = &[
    "169.254.169.254",
    "fd00:ec2::254",
    "metadata.google.internal",
    "metadata.azure.com",
    "100.100.100.200",
];
const SENSITIVE_TLDS: &[&str] = &["gov", "mil", "edu", "int"];

#[derive(Clone, Debug, PartialEq)]
pub struct CompiledRoePolicy {
    pub policy: Value,
    pub canonical_hash: String,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

pub struct WorkspacePolicy {
    pub workspace: PathBuf,
    pub approved_roe: Vec<u8>,
    pub approval_hash: String,
    pub compiled: CompiledRoePolicy,
}

/// Read the operator-owned RoE once. The admission resolver must recheck the
/// raw hash before provisioning and on every admitted operation.
pub fn read_workspace_policy(
    workspace_path: &str,
    options: &PolicyOptions,
) -> Result<WorkspacePolicy, String> {
    let workspace = resolved_workspace(workspace_path)?;
    let roe_path = workspace.join("plan/roe.json");
    if !roe_path.is_file() {
        return Err("OpenShell binding requires a materialized plan/roe.json".into());
    }
    let approved_roe = std::fs::read(&roe_path)
        .map_err(|error| format!("OpenShell cannot read plan/roe.json: {error}"))?;
    let document: Value = serde_json::from_slice(&approved_roe)
        .map_err(|_| "OpenShell binding requires a valid plan/roe.json".to_string())?;
    let machine = document
        .get("machine_enforcement")
        .filter(|value| value.is_object())
        .ok_or("OpenShell binding requires a materialized plan/roe.json")?;
    let compiled = compile_openshell_policy(machine, options);
    if !compiled.errors.is_empty() {
        return Err(format!(
            "RoE cannot be compiled into an OpenShell policy: {}",
            compiled.errors.join("; ")
        ));
    }
    let approval_hash = format!("{:x}", Sha256::digest(&approved_roe));
    Ok(WorkspacePolicy {
        workspace,
        approved_roe,
        approval_hash,
        compiled,
    })
}

#[derive(Clone, Debug)]
pub struct PolicyOptions {
    pub ports: Vec<u16>,
    pub binaries: Vec<String>,
}

impl PolicyOptions {
    pub fn from_environment() -> Result<Self, String> {
        let env = [
            "DECEPTICON_OPENSHELL_ROE_PORTS",
            "DECEPTICON_OPENSHELL_ROE_BINARIES",
        ]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok().map(|value| (key.into(), value)))
        .collect();
        Self::from_values(&env)
    }

    pub fn from_values(env: &HashMap<String, String>) -> Result<Self, String> {
        // Compose passes `${VAR:-}`: blank means unconfigured, not "allow nothing".
        let configured = |key| env.get(key).filter(|raw| !raw.trim().is_empty());
        let ports = if let Some(raw) = configured("DECEPTICON_OPENSHELL_ROE_PORTS") {
            let mut ports = BTreeSet::new();
            for token in raw
                .split(',')
                .map(str::trim)
                .filter(|token| !token.is_empty())
            {
                let port: i64 = token.parse().map_err(|_| {
                    format!("ValueError: DECEPTICON_OPENSHELL_ROE_PORTS: invalid port '{token}'")
                })?;
                if !(1..=65535).contains(&port) {
                    return Err(format!(
                        "ValueError: DECEPTICON_OPENSHELL_ROE_PORTS: port {port} out of range"
                    ));
                }
                ports.insert(port as u16);
            }
            ports.into_iter().collect()
        } else {
            DEFAULT_PORTS.to_vec()
        };
        let binaries = if let Some(raw) = configured("DECEPTICON_OPENSHELL_ROE_BINARIES") {
            raw.split(',')
                .map(str::trim)
                .filter(|path| !path.is_empty())
                .map(str::to_string)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect()
        } else {
            vec!["**".into()]
        };
        Ok(Self { ports, binaries })
    }
}

#[derive(Clone, Debug)]
struct ScopeRule {
    pattern: String,
    kind: String,
}

impl ScopeRule {
    fn parse(value: &Value) -> Option<Self> {
        if let Some(pattern) = value.as_str() {
            return Some(Self {
                pattern: pattern.into(),
                kind: "auto".into(),
            });
        }
        let pattern = value.get("target")?.as_str()?.to_string();
        if pattern.is_empty() {
            return None;
        }
        let kind = value
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("auto")
            .to_string();
        Some(Self { pattern, kind })
    }

    fn resolved_kind(&self) -> &str {
        if self.kind != "auto" {
            return &self.kind;
        }
        if network(&self.pattern).is_some() {
            return "cidr";
        }
        if self.pattern.contains(['*', '?']) {
            return "domain-glob";
        }
        "host"
    }

    /// Every reading of a denial: as this compiler reads it, and as the shared
    /// evaluator does, which also takes a netmask and an IPv6 host in a URL.
    fn denials(&self, deny: bool) -> Vec<(String, String)> {
        let shared = crate::roe::ScopeRule::new(&self.pattern, &self.kind);
        let shared = shared.identity(deny).map(|(kind, pattern)| {
            let pattern = pattern.trim_end_matches('.').to_lowercase();
            (kind.to_owned(), pattern)
        });
        let mut readings: Vec<_> = self.identity(deny).into_iter().chain(shared).collect();
        readings.dedup();
        readings
    }

    fn identity(&self, deny: bool) -> Option<(String, String)> {
        let pattern = network_scope_pattern(self, deny)?;
        let kind = if pattern == self.pattern {
            self.resolved_kind()
        } else {
            "host"
        };
        Some((kind.into(), pattern.trim_end_matches('.').to_lowercase()))
    }
}

#[derive(Clone, Debug)]
struct Machine {
    in_scope: Vec<ScopeRule>,
    out_of_scope: Vec<ScopeRule>,
    forbidden: Vec<String>,
    allow_cloud_metadata: bool,
    allow_sensitive_tlds: bool,
    forbidden_command_patterns: bool,
    max_concurrent_connections: bool,
    min_inter_request_delay_ms: bool,
}

impl Machine {
    fn parse(value: &Value) -> Self {
        let rules = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_array)
                .map_or_else(Vec::new, |items| {
                    items.iter().filter_map(ScopeRule::parse).collect()
                })
        };
        let forbidden = value
            .get("forbidden_destinations")
            .and_then(Value::as_array)
            .map_or_else(Vec::new, |items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            });
        Self {
            in_scope: rules("in_scope"),
            out_of_scope: rules("out_of_scope"),
            forbidden,
            allow_cloud_metadata: value
                .get("allow_cloud_metadata")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            allow_sensitive_tlds: value
                .get("allow_sensitive_tlds")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            forbidden_command_patterns: value
                .get("forbidden_command_patterns")
                .and_then(Value::as_array)
                .is_some_and(|items| !items.is_empty()),
            max_concurrent_connections: value
                .get("max_concurrent_connections")
                .is_some_and(|number| !number.is_null() && number != 0),
            min_inter_request_delay_ms: value
                .get("min_inter_request_delay_ms")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                != 0,
        }
    }

    fn forbidden_rules(&self) -> Vec<(String, ScopeRule, bool)> {
        let mut result = self
            .forbidden
            .iter()
            .cloned()
            .map(|pattern| {
                (
                    format!("forbidden {pattern}"),
                    ScopeRule {
                        pattern,
                        kind: "auto".into(),
                    },
                    false,
                )
            })
            .collect::<Vec<_>>();
        if !self.allow_cloud_metadata {
            result.extend(FORBIDDEN_METADATA.iter().map(|pattern| {
                (
                    format!("forbidden {pattern}"),
                    ScopeRule {
                        pattern: (*pattern).into(),
                        kind: "auto".into(),
                    },
                    false,
                )
            }));
        }
        result.extend(
            self.out_of_scope
                .iter()
                .cloned()
                .map(|rule| (format!("out_of_scope {}", rule.pattern), rule, true)),
        );
        result
    }
}

fn network(pattern: &str) -> Option<IpNet> {
    IpNet::from_str(pattern)
        .ok()
        .map(|network| network.trunc())
        .or_else(|| {
            IpAddr::from_str(pattern)
                .ok()
                .and_then(|ip| IpNet::new(ip, if ip.is_ipv4() { 32 } else { 128 }).ok())
        })
}

fn url_port(pattern: &str) -> Option<u16> {
    let (_, after_scheme) = pattern.split_once("://")?;
    let authority = after_scheme
        .split(['/', '?', '#'])
        .next()?
        .rsplit('@')
        .next()?;
    let port = if authority.starts_with('[') {
        authority.split_once("]:")?.1
    } else {
        authority.rsplit_once(':')?.1
    };
    port.parse().ok()
}

fn network_scope_pattern(rule: &ScopeRule, deny: bool) -> Option<String> {
    if !rule.pattern.to_ascii_lowercase().starts_with("http://")
        && !rule.pattern.to_ascii_lowercase().starts_with("https://")
    {
        return Some(rule.pattern.clone());
    }
    let parsed = Url::parse(&rule.pattern).ok()?;
    if rule.kind != "auto" && rule.kind != "host" {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    if !deny && (parsed.path() != "/" || parsed.query().is_some() || parsed.fragment().is_some()) {
        return None;
    }
    let port = url_port(&rule.pattern);
    let default_port = if parsed.scheme().eq_ignore_ascii_case("https") {
        443
    } else {
        80
    };
    if !deny && port.is_some_and(|value| value != default_port) {
        return None;
    }
    parsed.host_str().map(str::to_string)
}

fn covers(kind: &str, pattern: &str, host: &str) -> bool {
    let target = host.trim_end_matches('.').to_lowercase();
    match kind {
        "cidr" => parse_address(&target)
            .zip(parse_network(pattern))
            .is_some_and(|(ip, net)| net.contains(&ip)),
        "domain-glob" => matches_domain_glob(pattern.trim_end_matches('.'), &target),
        _ => pattern.trim_end_matches('.').eq_ignore_ascii_case(&target),
    }
}

fn intersects(allow: &(String, String), deny: &(String, String)) -> bool {
    let (ak, ap) = allow;
    let (dk, dp) = deny;
    if ak == "ip" || ak == "cidr" {
        let Some(a) = network(ap) else { return true };
        if dk == "ip" || dk == "cidr" {
            let Some(d) = parse_network(dp) else {
                return true;
            };
            return a.addr().is_ipv4() == d.addr().is_ipv4()
                && (a.contains(&d.network()) || d.contains(&a.network()));
        }
        if dk == "domain-glob" {
            let alphabet = if a.addr().is_ipv4() {
                "0123456789.*?"
            } else {
                "0123456789abcdef:*?"
            };
            return dp.chars().all(|ch| alphabet.contains(ch));
        }
        return IpAddr::from_str(dp).is_ok_and(|ip| a.contains(&ip));
    }
    if ak == "host" {
        return covers(dk, dp, ap);
    }
    if ak == "domain-glob" {
        if dk == "ip" || dk == "cidr" {
            let alphabet = if parse_network(dp).is_some_and(|net| net.addr().is_ipv4()) {
                "0123456789.*?"
            } else {
                "0123456789abcdef:*?"
            };
            return ap.chars().all(|ch| alphabet.contains(ch));
        }
        if dk == "host" {
            return covers(ak, ap, dp);
        }
        let allowed: Vec<_> = ap.split('.').collect();
        let denied: Vec<_> = dp.split('.').collect();
        if allowed.len() != denied.len() {
            return false;
        }
        return !denied[0].is_empty()
            && denied[1..]
                .iter()
                .zip(&allowed[1..])
                .all(|(pattern, host)| matches_domain_glob(pattern, host));
    }
    true
}

pub(crate) fn python_canonical(value: &Value) -> Result<Vec<u8>, String> {
    fn write_string(value: &str, output: &mut String) -> Result<(), String> {
        let escaped = serde_json::to_string(value).map_err(|error| error.to_string())?;
        for ch in escaped.chars() {
            let code = ch as u32;
            if code <= 127 {
                output.push(ch);
            } else if code <= 0xffff {
                output.push_str(&format!("\\u{code:04x}"));
            } else {
                let value = code - 0x10000;
                output.push_str(&format!(
                    "\\u{:04x}\\u{:04x}",
                    0xd800 + (value >> 10),
                    0xdc00 + (value & 0x3ff)
                ));
            }
        }
        Ok(())
    }
    fn write_value(value: &Value, output: &mut String) -> Result<(), String> {
        match value {
            Value::Null => output.push_str("null"),
            Value::Bool(boolean) => output.push_str(if *boolean { "true" } else { "false" }),
            Value::Number(number) => output.push_str(&number.to_string()),
            Value::String(string) => write_string(string, output)?,
            Value::Array(items) => {
                output.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        output.push(',');
                    }
                    write_value(item, output)?;
                }
                output.push(']');
            }
            Value::Object(map) => {
                output.push('{');
                let mut keys: Vec<_> = map.keys().collect();
                keys.sort();
                for (index, key) in keys.iter().enumerate() {
                    if index > 0 {
                        output.push(',');
                    }
                    write_string(key, output)?;
                    output.push(':');
                    write_value(&map[*key], output)?;
                }
                output.push('}');
            }
        }
        Ok(())
    }
    let mut result = String::new();
    write_value(value, &mut result)?;
    Ok(result.into_bytes())
}

pub(crate) fn verify_compiled_hash(compiled: &CompiledRoePolicy) -> Result<(), String> {
    if !compiled.errors.is_empty() || compiled.canonical_hash.is_empty() {
        return Err("RoE policy has not passed compilation".into());
    }
    let actual = format!("{:x}", Sha256::digest(python_canonical(&compiled.policy)?));
    if actual != compiled.canonical_hash {
        return Err("RoE policy changed after compilation".into());
    }
    Ok(())
}

pub fn compile_openshell_policy(machine: &Value, options: &PolicyOptions) -> CompiledRoePolicy {
    let rules = Machine::parse(machine);
    let mut errors = Vec::new();
    if let Some(Err(error)) = machine.as_object().map(MachineEnforcement::from_block) {
        errors.push(error);
    }
    if rules.in_scope.is_empty() {
        errors.push("in_scope is empty: a compiled kernel policy would deny all network egress; scope entries are required (explicit operator decision)".into());
    }
    let denied = rules.forbidden_rules();
    for rule in &rules.in_scope {
        let Some(allow) = rule.identity(false) else {
            continue;
        };
        let (kind, pattern) = &allow;
        if (kind == "host" || kind == "domain-glob") && !rules.allow_sensitive_tlds {
            for tld in SENSITIVE_TLDS {
                if pattern == tld || pattern.ends_with(&format!(".{tld}")) {
                    errors.push(format!(
                        "in_scope '{pattern}' kernel-covers sensitive TLD .{tld}"
                    ));
                }
            }
        }
        for (label, deny_rule, is_deny) in &denied {
            let readings = deny_rule.denials(*is_deny);
            if readings.iter().any(|deny| intersects(&allow, deny)) {
                errors.push(format!("in_scope '{pattern}' kernel-covers {label}; narrow the scope so the kernel is never wider than the parser"));
            }
        }
    }
    let mut ports = options.ports.iter().copied().collect::<BTreeSet<_>>();
    for rule in &rules.in_scope {
        if (rule.pattern.to_ascii_lowercase().starts_with("http://")
            || rule.pattern.to_ascii_lowercase().starts_with("https://"))
            && let Some(port) = url_port(&rule.pattern)
        {
            ports.insert(port);
        }
    }
    let ports = ports.into_iter().collect::<Vec<_>>();
    let mut endpoints = Vec::new();
    for rule in &rules.in_scope {
        let Some(pattern) = network_scope_pattern(rule, false) else {
            errors.push(format!("in_scope '{}': URL form cannot become a network rule (non-default port, credentials, path/query/fragment)", rule.pattern));
            continue;
        };
        let kind = if pattern == rule.pattern {
            rule.resolved_kind()
        } else {
            "host"
        };
        match kind {
            "host" | "domain-glob" => {
                if kind == "domain-glob"
                    && (!pattern.starts_with("*.") || pattern[2..].contains(['*', '?']))
                {
                    errors.push(format!("in_scope glob '{pattern}': only leading single-label '*.base' wildcards are kernel-proven; enumerate hosts or use '*.base'"));
                    continue;
                }
                endpoints.push(json!({
                    "host":pattern.trim_end_matches('.').to_lowercase(),
                    "ports":ports,"protocol":"rest","enforcement":"enforce","access":"full"
                }));
            }
            "cidr" | "ip" => endpoints.push(json!({
                "ports":ports,"allowed_ips":[pattern],"enforcement":"enforce","access":"full"
            })),
            other => errors.push(format!("in_scope '{pattern}': unknown rule kind '{other}'")),
        }
    }
    if !errors.is_empty() {
        return CompiledRoePolicy {
            policy: json!({}),
            canonical_hash: String::new(),
            errors,
            warnings: Vec::new(),
        };
    }
    endpoints.sort_by(|left, right| {
        let key = |item: &Value| {
            item.get("host")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| {
                    item.get("allowed_ips")
                        .and_then(Value::as_array)
                        .map(|ips| {
                            ips.iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(",")
                        })
                })
                .unwrap_or_default()
        };
        key(left).cmp(&key(right))
    });
    let binaries: Vec<Value> = options
        .binaries
        .iter()
        .map(|path| json!({"path":path}))
        .collect();
    let policy = json!({
        "version":1,
        "filesystem_policy":{"include_workdir":true,"read_write":["/dev/ptmx","/dev/tty","/dev/pts"]},
        "landlock":{"compatibility":"hard_requirement"},
        "process":{"run_as_user":"1000","run_as_group":"1000"},
        "network_policies":{
            "roe_in_scope":{"name":"roe-in-scope","endpoints":endpoints,"binaries":binaries}
        }
    });
    let canonical_hash = match python_canonical(&policy) {
        Ok(bytes) => format!("{:x}", Sha256::digest(bytes)),
        Err(error) => {
            return CompiledRoePolicy {
                policy: json!({}),
                canonical_hash: String::new(),
                errors: vec![format!("Cannot serialize OpenShell policy: {error}")],
                warnings: Vec::new(),
            };
        }
    };
    let mut warnings = Vec::new();
    for (name, present) in [
        (
            "forbidden_command_patterns",
            rules.forbidden_command_patterns,
        ),
        (
            "max_concurrent_connections",
            rules.max_concurrent_connections,
        ),
        (
            "min_inter_request_delay_ms",
            rules.min_inter_request_delay_ms,
        ),
    ] {
        if present {
            warnings.push(format!(
                "machine_enforcement.{name} is set but not enforced; remove it"
            ));
        }
    }
    CompiledRoePolicy {
        policy,
        canonical_hash,
        errors,
        warnings,
    }
}

fn resolved_workspace(path: &str) -> Result<PathBuf, String> {
    // POSIX workspace strings are part of the recorded sandbox identity.
    // On Windows they are not absolute, and joining the current drive would
    // both change that identity and reject the resulting Prefix component.
    #[cfg(windows)]
    if is_posix_virtual_workspace(path) {
        return Ok(PathBuf::from(normalize_posix_virtual(path)?));
    }
    let input = Path::new(path);
    let absolute = if input.is_absolute() {
        input.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| error.to_string())?
            .join(input)
    };
    if let Ok(real) = absolute.canonicalize() {
        return Ok(strip_verbatim_prefix(real));
    }
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => normalized.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            Component::Normal(part) => normalized.push(part),
        }
    }
    Ok(normalized)
}

#[cfg(windows)]
fn is_posix_virtual_workspace(path: &str) -> bool {
    path.starts_with('/') && !path.starts_with("//")
}

#[cfg(windows)]
fn normalize_posix_virtual(path: &str) -> Result<String, String> {
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return Err("Unsupported workspace path".into());
                }
            }
            other if other.contains('\\') => return Err("Unsupported workspace path".into()),
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        Ok("/".into())
    } else {
        Ok(format!("/{}", parts.join("/")))
    }
}

fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(stripped) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{stripped}"));
    }
    if let Some(stripped) = text.strip_prefix(r"\\?\") {
        return PathBuf::from(stripped);
    }
    path
}

pub fn sandbox_binding_digest(
    workspace_path: &str,
    roe_hash: &str,
    approval_hash: &str,
) -> Result<String, String> {
    for digest in [roe_hash, approval_hash] {
        if digest.len() != 64
            || !digest
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        {
            return Err("Full canonical policy and approval SHA256 required".into());
        }
    }
    let workspace = resolved_workspace(workspace_path)?;
    identity_digest(&json!({
        "version":1,"workspace":workspace.to_string_lossy(),"policy":roe_hash,"approval":approval_hash
    }))
}

fn identity_digest(identity: &Value) -> Result<String, String> {
    let canonical = python_canonical(identity)?;
    Ok(BASE32_NOPAD
        .encode(&Sha256::digest(canonical))
        .to_lowercase())
}

/// Identifies the engagement that owns a sandbox. It never depends on the
/// policy, so an approval reaches the running sandbox.
pub(super) fn engagement_digest(workspace_path: &str) -> Result<String, String> {
    owner_digest(bound_engagement().as_deref(), workspace_path)
}

fn owner_digest(bound: Option<&str>, workspace_path: &str) -> Result<String, String> {
    let identity = match bound {
        // Launcher-bound stacks mount every engagement at /workspace.
        Some(engagement) => json!({"version":1,"engagement":engagement}),
        None => {
            let workspace = resolved_workspace(workspace_path)?;
            json!({"version":1,"workspace":workspace.to_string_lossy()})
        }
    };
    identity_digest(&identity)
}

/// The name of the engagement's one sandbox. The hashes do not change it; they
/// stay in the signature because a Work graph pinned caller passes them.
pub fn sandbox_name(
    workspace_path: &str,
    _roe_hash: &str,
    _approval_hash: &str,
) -> Result<String, String> {
    let digest = engagement_digest(workspace_path)?;
    Ok(format!("dcpt-{}", &digest[..14]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_policy_requires_materialized_machine_roe() {
        let workspace = tempfile::tempdir().expect("workspace");
        let path = workspace.path().to_str().expect("path");
        let options = PolicyOptions::from_values(&HashMap::new()).expect("options");
        assert!(read_workspace_policy(path, &options).is_err());
        std::fs::create_dir(workspace.path().join("plan")).expect("plan");
        std::fs::write(workspace.path().join("plan/roe.json"), b"{}").expect("empty roe");
        assert!(read_workspace_policy(path, &options).is_err());
        let raw = br#"{"machine_enforcement":{"in_scope":["example.com"]}}"#;
        std::fs::write(workspace.path().join("plan/roe.json"), raw).expect("roe");
        let policy = read_workspace_policy(path, &options).expect("compiled");
        assert_eq!(policy.approved_roe, raw);
        assert_eq!(policy.approval_hash, format!("{:x}", Sha256::digest(raw)));
        assert!(!policy.compiled.canonical_hash.is_empty());
    }

    #[test]
    fn blank_env_values_keep_the_default_ports_and_binaries() {
        // docker-compose passes `${VAR:-}`, so an unconfigured knob arrives blank.
        let machine = json!({"in_scope":["example.com"]});
        for blank in ["", "  \t"] {
            let env = HashMap::from([
                ("DECEPTICON_OPENSHELL_ROE_PORTS".into(), blank.into()),
                ("DECEPTICON_OPENSHELL_ROE_BINARIES".into(), blank.into()),
            ]);
            let options = PolicyOptions::from_values(&env).expect("options");
            let compiled = compile_openshell_policy(&machine, &options);
            let section = &compiled.policy["network_policies"]["roe_in_scope"];
            assert_eq!(
                section["endpoints"][0]["ports"],
                json!([80, 443, 8000, 8080, 8443]),
                "{blank:?}"
            );
            assert_eq!(section["binaries"], json!([{"path":"**"}]), "{blank:?}");
        }
    }

    #[test]
    fn engagement_policy_grants_only_roe_destinations() {
        let options = PolicyOptions::from_values(&HashMap::new()).expect("options");
        let policy = compile_openshell_policy(&json!({"in_scope":["example.com"]}), &options);
        assert_eq!(
            policy.policy["network_policies"],
            json!({"roe_in_scope":{
                "name":"roe-in-scope",
                "binaries":[{"path":"**"}],
                "endpoints":[{
                    "host":"example.com","ports":[80,443,8000,8080,8443],
                    "protocol":"rest","enforcement":"enforce","access":"full"
                }]
            }})
        );
    }

    #[test]
    fn a_launcher_bound_process_owns_by_engagement_name() {
        let alpha = owner_digest(Some("alpha"), "/workspace").unwrap();
        assert_ne!(owner_digest(Some("beta"), "/workspace").unwrap(), alpha);
        assert_eq!(
            owner_digest(Some("alpha"), "/tmp/elsewhere").unwrap(),
            alpha
        );
        assert_ne!(owner_digest(None, "/workspace").unwrap(), alpha);
    }

    #[test]
    fn a_policy_change_moves_the_binding_and_keeps_the_sandbox_name() {
        let options = PolicyOptions::from_values(&HashMap::new()).expect("options");
        let policy = compile_openshell_policy(&json!({"in_scope":["example.com"]}), &options);
        let old_hash = "e91330a791f6820537e0a88b9ac224fd64ddab8e7b84599120c87aaf52833dee";
        let approval = format!("{:x}", Sha256::digest(b"approved"));
        assert_ne!(policy.canonical_hash, old_hash);
        assert_ne!(
            sandbox_binding_digest("/tmp/native-policy", &policy.canonical_hash, &approval)
                .unwrap(),
            sandbox_binding_digest("/tmp/native-policy", old_hash, &approval).unwrap()
        );
        let name = sandbox_name("/tmp/native-policy", &policy.canonical_hash, &approval).unwrap();
        assert_eq!(
            sandbox_name("/tmp/native-policy", old_hash, &approval).unwrap(),
            name
        );
        assert_ne!(
            sandbox_name("/tmp/other-policy", old_hash, &approval).unwrap(),
            name
        );
    }

    #[test]
    fn recorded_python_policy_cases_match() {
        for line in include_str!("../../fixtures/policy_compiler.jsonl").lines() {
            let record: Value = serde_json::from_str(line).expect("record");
            let name = record["name"].as_str().expect("name");
            if name == "binding_identity" {
                let workspace = record["workspace"].as_str().expect("workspace");
                let policy = record["policy_hash"].as_str().expect("policy hash");
                let approval = record["approval_hash"].as_str().expect("approval hash");
                assert_eq!(
                    sandbox_binding_digest(workspace, policy, approval).expect("binding"),
                    record["result"]["digest"],
                    "{name}"
                );
                // The recorded name is Python's, which still follows the binding.
                continue;
            }
            let env: HashMap<String, String> =
                serde_json::from_value(record["env"].clone()).expect("env");
            let options = PolicyOptions::from_values(&env);
            if let Some(expected) = record["result"]["exception"].as_str() {
                assert_eq!(options.expect_err(name).to_string(), expected, "{name}");
                continue;
            }
            let compiled = compile_openshell_policy(&record["machine"], &options.expect(name));
            let mut historical = compiled.policy.clone();
            if let Some(object) = historical.as_object_mut() {
                object.remove("landlock");
                object.remove("process");
            }
            assert_eq!(historical, record["result"]["policy"], "{name} policy");
            if !compiled.canonical_hash.is_empty() {
                assert_eq!(
                    format!(
                        "{:x}",
                        Sha256::digest(python_canonical(&historical).unwrap())
                    ),
                    record["result"]["canonical_hash"],
                    "{name} historical hash"
                );
                assert_ne!(compiled.canonical_hash, record["result"]["canonical_hash"]);
                verify_compiled_hash(&compiled).expect("native startup policy is hash-bound");
            }
            assert_eq!(
                json!(compiled.errors),
                record["result"]["errors"],
                "{name} errors"
            );
            assert_eq!(
                json!(compiled.warnings),
                record["result"]["warnings"],
                "{name} warnings"
            );
        }
    }
}
