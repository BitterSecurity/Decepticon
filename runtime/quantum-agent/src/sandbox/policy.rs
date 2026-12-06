//! Convert an approved RoE policy to the official OpenShell protobuf and
//! compare the effective policy reported by the gateway.

use std::collections::{HashMap, HashSet};

use openshell_sdk::raw::proto::{
    FilesystemPolicy, NetworkAccessPreset, NetworkBinary, NetworkEndpoint, NetworkEnforcementMode,
    NetworkPolicyRule, SandboxPolicy,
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
    network_policies: HashMap<String, RuleWire>,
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
    enforcement: String,
    access: String,
    #[serde(default)]
    allowed_ips: Vec<String>,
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
    let mut network_policies = HashMap::new();
    for (key, rule) in wire.network_policies {
        let mut endpoints = Vec::with_capacity(rule.endpoints.len());
        for endpoint in rule.endpoints {
            let enforcement = match endpoint.enforcement.as_str() {
                "enforce" => NetworkEnforcementMode::Enforce as i32,
                _ => return Err("RoE network endpoint is not enforced".into()),
            };
            let access = match endpoint.access.as_str() {
                "full" => NetworkAccessPreset::Full as i32,
                _ => return Err("Unsupported RoE network access preset".into()),
            };
            if endpoint
                .ports
                .iter()
                .any(|port| !(1..=65535).contains(port))
            {
                return Err("Invalid RoE network endpoint port".into());
            }
            endpoints.push(NetworkEndpoint {
                host: endpoint.host,
                ports: endpoint.ports,
                protocol: endpoint.protocol,
                enforcement,
                access,
                allowed_ips: endpoint.allowed_ips,
                ..Default::default()
            });
        }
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

    fn policy() -> SandboxPolicy {
        let options = PolicyOptions::from_values(&HashMap::new()).expect("options");
        let compiled = compile_openshell_policy(
            &json!({"in_scope":["example.com","10.10.0.0/24"]}),
            &options,
        );
        compiled_to_proto(&compiled).expect("proto policy")
    }

    #[test]
    fn compiled_policy_preserves_enforced_host_and_cidr_endpoints() {
        let policy = policy();
        assert_eq!(policy.version, 1);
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
                    && endpoint.enforcement == NetworkEnforcementMode::Enforce as i32)
        );
        assert!(
            endpoints.iter().any(
                |endpoint| endpoint.allowed_ips == ["10.10.0.0/24"] && endpoint.host.is_empty()
            )
        );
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
        effective.process = Some(Default::default());
        assert!(effective_policy_matches(&effective, &compiled).is_err());
        effective.process = None;
        effective
            .filesystem
            .as_mut()
            .expect("filesystem")
            .include_workdir = false;
        assert!(effective_policy_matches(&effective, &compiled).is_err());
    }
}
