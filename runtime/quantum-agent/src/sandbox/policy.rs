//! Convert an approved RoE policy to the official OpenShell protobuf and
//! compare the effective policy reported by the gateway.

use std::collections::{HashMap, HashSet};

use openshell_sdk::raw::proto::{
    FilesystemPolicy, LandlockPolicy, NetworkAccessPreset, NetworkBinary, NetworkEndpoint,
    NetworkEnforcementMode, NetworkPolicyRule, NetworkTlsMode, ProcessPolicy, SandboxPolicy,
};
use serde::Deserialize;

use super::roe::{CompiledRoePolicy, verify_compiled_hash};

const BASELINE_READ_ONLY: &[&str] = &[
    "/usr",
    "/lib",
    "/etc",
    "/app",
    "/var/log",
    "/proc",
    "/dev/urandom",
];
const BASELINE_READ_WRITE: &[&str] = &["/tmp", "/dev/null"];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyWire {
    version: u32,
    filesystem_policy: FilesystemWire,
    landlock: LandlockWire,
    process: ProcessWire,
    network_policies: HashMap<String, RuleWire>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LandlockWire {
    compatibility: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProcessWire {
    run_as_user: String,
    run_as_group: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FilesystemWire {
    include_workdir: bool,
    #[serde(default)]
    read_only: Vec<String>,
    #[serde(default)]
    read_write: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleWire {
    name: String,
    endpoints: Vec<EndpointWire>,
    #[serde(default)]
    binaries: Vec<BinaryWire>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BinaryWire {
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EndpointWire {
    #[serde(default)]
    host: String,
    ports: Vec<u32>,
    #[serde(default)]
    protocol: String,
    #[serde(default)]
    enforcement: String,
    #[serde(default)]
    access: String,
    #[serde(default)]
    tls: String,
    #[serde(default)]
    allowed_ips: Vec<String>,
}

impl EndpointWire {
    /// Hostnames are inspected so that `Host` must match the approval. Addresses
    /// pass through unread. No other combination is accepted.
    fn into_proto(self) -> Result<NetworkEndpoint, String> {
        if self.ports.iter().any(|port| !(1..=65535).contains(port)) {
            return Err("Invalid RoE network endpoint port".into());
        }
        let settings = (
            self.protocol.as_str(),
            self.enforcement.as_str(),
            self.access.as_str(),
            self.tls.as_str(),
        );
        match (self.host.is_empty(), self.allowed_ips.is_empty(), settings) {
            (false, true, ("rest", "enforce", "full", "")) => Ok(NetworkEndpoint {
                host: self.host,
                ports: self.ports,
                protocol: self.protocol,
                enforcement: NetworkEnforcementMode::Enforce as i32,
                access: NetworkAccessPreset::Full as i32,
                ..Default::default()
            }),
            (true, false, ("", "", "", "skip")) => Ok(NetworkEndpoint {
                ports: self.ports,
                allowed_ips: self.allowed_ips,
                tls: NetworkTlsMode::Skip as i32,
                ..Default::default()
            }),
            _ => Err("Unsupported RoE network endpoint".into()),
        }
    }
}

/// Accept only the fields and enum values emitted by the pinned Python RoE
/// compiler. Unsupported policy additions must be reviewed before admission.
pub fn compiled_to_proto(compiled: &CompiledRoePolicy) -> Result<SandboxPolicy, String> {
    verify_compiled_hash(compiled)?;
    let wire: PolicyWire = serde_json::from_value(compiled.policy.clone())
        .map_err(|error| format!("Unsupported RoE OpenShell policy: {error}"))?;
    if wire.version != 1 || !wire.filesystem_policy.include_workdir {
        return Err("Unsupported RoE OpenShell policy version or filesystem scope".into());
    }
    if wire.landlock.compatibility != "hard_requirement" {
        return Err("OpenShell RoE requires fail-closed Landlock".into());
    }
    if wire.process.run_as_user != "1000" || wire.process.run_as_group != "1000" {
        return Err("OpenShell RoE requires workload UID:GID 1000:1000".into());
    }
    let mut network_policies = HashMap::new();
    for (key, rule) in wire.network_policies {
        let endpoints = rule
            .endpoints
            .into_iter()
            .map(EndpointWire::into_proto)
            .collect::<Result<_, _>>()?;
        network_policies.insert(
            key,
            NetworkPolicyRule {
                name: rule.name,
                endpoints,
                binaries: rule
                    .binaries
                    .into_iter()
                    .map(|binary| NetworkBinary { path: binary.path })
                    .collect(),
            },
        );
    }
    Ok(SandboxPolicy {
        version: wire.version,
        filesystem: Some(FilesystemPolicy {
            include_workdir: wire.filesystem_policy.include_workdir,
            read_only: wire.filesystem_policy.read_only,
            read_write: wire.filesystem_policy.read_write,
        }),
        landlock: Some(LandlockPolicy {
            compatibility: wire.landlock.compatibility,
        }),
        process: Some(ProcessPolicy {
            run_as_user: wire.process.run_as_user,
            run_as_group: wire.process.run_as_group,
        }),
        network_policies,
        ..Default::default()
    })
}

/// The supervisor may add its documented proxy baseline paths. No other
/// effective permission, policy field, network rule or process setting may
/// differ from the approved policy.
pub fn effective_policy_matches(
    effective: &SandboxPolicy,
    compiled: &SandboxPolicy,
) -> Result<(), String> {
    if effective.network_policies != compiled.network_policies {
        return Err("OpenShell effective policy does not match compiled RoE".into());
    }
    if effective.process != compiled.process {
        return Err("OpenShell effective policy process block does not match compiled RoE".into());
    }
    if effective.landlock != compiled.landlock {
        return Err("OpenShell effective policy landlock block does not match compiled RoE".into());
    }
    let expected = compiled
        .filesystem
        .as_ref()
        .ok_or("Compiled RoE has no filesystem policy")?;
    let actual = effective
        .filesystem
        .as_ref()
        .ok_or("OpenShell effective policy has no filesystem policy")?;
    if expected.include_workdir && !actual.include_workdir {
        return Err("OpenShell effective policy dropped include_workdir".into());
    }
    for (wanted, found, baseline, label) in [
        (
            &expected.read_only,
            &actual.read_only,
            BASELINE_READ_ONLY,
            "read-only",
        ),
        (
            &expected.read_write,
            &actual.read_write,
            BASELINE_READ_WRITE,
            "read-write",
        ),
    ] {
        let wanted: HashSet<_> = wanted.iter().map(String::as_str).collect();
        let found: HashSet<_> = found.iter().map(String::as_str).collect();
        if !wanted.is_subset(&found) {
            return Err(format!(
                "OpenShell effective policy dropped operator {label} grants"
            ));
        }
        let baseline: HashSet<_> = baseline.iter().copied().collect();
        if !found
            .difference(&wanted)
            .all(|extra| baseline.contains(extra))
        {
            return Err(format!(
                "OpenShell effective policy added unauthorized {label} grants"
            ));
        }
    }
    let mut normalized = effective.clone();
    if let Some(filesystem) = normalized.filesystem.as_mut() {
        filesystem.read_only.clone_from(&expected.read_only);
        filesystem.read_write.clone_from(&expected.read_write);
    }
    if normalized != *compiled {
        return Err("OpenShell effective policy does not match compiled RoE".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::roe::{PolicyOptions, compile_openshell_policy};
    use super::*;
    use serde_json::json;
    use sha2::Digest;

    fn policy() -> SandboxPolicy {
        let options = PolicyOptions::from_values(&HashMap::new()).expect("options");
        let compiled = compile_openshell_policy(
            &json!({"in_scope":["example.com","10.10.0.0/24"]}),
            &options,
        );
        compiled_to_proto(&compiled).expect("proto policy")
    }

    #[test]
    fn compiled_policy_inspects_hosts_and_passes_addresses_through() {
        let policy = policy();
        assert_eq!(policy.version, 1);
        assert_eq!(
            policy.landlock.as_ref().expect("landlock").compatibility,
            "hard_requirement"
        );
        assert_eq!(
            policy.process.as_ref().expect("process").run_as_user,
            "1000"
        );
        assert_eq!(
            policy.process.as_ref().expect("process").run_as_group,
            "1000"
        );
        assert_eq!(
            policy.filesystem.as_ref().expect("filesystem").read_write,
            ["/dev/ptmx", "/dev/tty", "/dev/pts"]
        );
        let endpoints = &policy.network_policies["roe_in_scope"].endpoints;
        assert_eq!(endpoints.len(), 2);
        assert!(
            endpoints
                .iter()
                .any(|endpoint| endpoint.host == "example.com"
                    && endpoint.protocol == "rest"
                    && endpoint.enforcement == NetworkEnforcementMode::Enforce as i32
                    && endpoint.tls != NetworkTlsMode::Skip as i32)
        );
        assert!(
            endpoints
                .iter()
                .any(|endpoint| endpoint.allowed_ips == ["10.10.0.0/24"]
                    && endpoint.host.is_empty()
                    && endpoint.protocol.is_empty()
                    && endpoint.tls == NetworkTlsMode::Skip as i32)
        );
    }

    #[test]
    fn a_hostname_cannot_be_passed_through_unread() {
        for endpoint in [
            json!({"host":"example.com","ports":[443],"tls":"skip"}),
            json!({"host":"example.com","ports":[443],"tls":"skip","allowed_ips":["10.0.0.1"]}),
        ] {
            let wire: EndpointWire = serde_json::from_value(endpoint).expect("wire endpoint");
            assert!(wire.into_proto().is_err());
        }
    }

    #[test]
    fn only_documented_supervisor_baseline_is_accepted() {
        let compiled = policy();
        let mut effective = compiled.clone();
        effective
            .filesystem
            .as_mut()
            .expect("filesystem")
            .read_only
            .push("/usr".into());
        effective
            .filesystem
            .as_mut()
            .expect("filesystem")
            .read_write
            .push("/tmp".into());
        assert!(effective_policy_matches(&effective, &compiled).is_ok());
        effective
            .filesystem
            .as_mut()
            .expect("filesystem")
            .read_write
            .push("/root".into());
        assert!(effective_policy_matches(&effective, &compiled).is_err());
        effective
            .filesystem
            .as_mut()
            .expect("filesystem")
            .read_write
            .pop();
        effective
            .network_policies
            .get_mut("roe_in_scope")
            .expect("rule")
            .endpoints[0]
            .ports
            .push(22);
        assert!(effective_policy_matches(&effective, &compiled).is_err());
    }

    #[test]
    fn changed_compiled_policy_cannot_be_provisioned_with_old_hash() {
        let options = PolicyOptions::from_values(&HashMap::new()).expect("options");
        let mut compiled = compile_openshell_policy(&json!({"in_scope":["example.com"]}), &options);
        compiled.policy["network_policies"]["roe_in_scope"]["endpoints"][0]["ports"] = json!([22]);
        assert_eq!(
            compiled_to_proto(&compiled).err().as_deref(),
            Some("RoE policy changed after compilation")
        );
    }

    #[test]
    fn changed_process_and_workdir_policy_are_rejected() {
        let compiled = policy();
        let mut effective = compiled.clone();
        effective.process = None;
        assert!(effective_policy_matches(&effective, &compiled).is_err());
        effective = compiled.clone();
        effective.landlock = None;
        assert!(effective_policy_matches(&effective, &compiled).is_err());
        effective = compiled.clone();
        effective
            .filesystem
            .as_mut()
            .expect("filesystem")
            .include_workdir = false;
        assert!(effective_policy_matches(&effective, &compiled).is_err());
    }

    #[test]
    fn weakened_native_startup_policy_is_refused_even_with_a_matching_hash() {
        let options = PolicyOptions::from_values(&HashMap::new()).expect("options");
        let mut compiled = compile_openshell_policy(&json!({"in_scope":["example.com"]}), &options);
        for (field, value) in [
            ("landlock", json!({"compatibility":"best_effort"})),
            ("process", json!({"run_as_user":"0","run_as_group":"0"})),
        ] {
            let original = compiled.policy[field].clone();
            compiled.policy[field] = value;
            compiled.canonical_hash = format!(
                "{:x}",
                sha2::Sha256::digest(
                    super::super::roe::python_canonical(&compiled.policy).unwrap()
                )
            );
            assert!(compiled_to_proto(&compiled).is_err());
            compiled.policy[field] = original;
        }
    }
}
