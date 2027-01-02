use std::collections::HashMap;
use std::net::Ipv4Addr;

use openshell_sdk::raw::proto::{
    FilesystemPolicy, NetworkBinary, NetworkEndpoint, NetworkPolicyRule, NetworkTlsMode,
    ProcessPolicy, SandboxPolicy,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::roe::python_canonical;

const BLOCKED_IPV4: &[&str] = &[
    "0.0.0.0/8",
    "10.0.0.0/8",
    "100.64.0.0/10",
    "127.0.0.0/8",
    "169.254.0.0/16",
    "172.16.0.0/12",
    "192.0.0.0/24",
    "192.0.2.0/24",
    "192.88.99.0/24",
    "192.168.0.0/16",
    "198.18.0.0/15",
    "198.51.100.0/24",
    "203.0.113.0/24",
    "224.0.0.0/4",
    "240.0.0.0/4",
];

pub struct PublicWebPolicy {
    pub document: Value,
    pub canonical_hash: String,
    pub proto: SandboxPolicy,
}

fn allowed_ipv4() -> Vec<String> {
    let mut intervals = vec![(0_u64, u32::MAX as u64)];
    for cidr in BLOCKED_IPV4 {
        let network: ipnet::Ipv4Net = cidr.parse().expect("static blocked IPv4 CIDR");
        let low = u32::from(network.network()) as u64;
        let high = u32::from(network.broadcast()) as u64;
        intervals = intervals
            .into_iter()
            .flat_map(|(start, end)| {
                if end < low || start > high {
                    return vec![(start, end)];
                }
                let mut pieces = Vec::with_capacity(2);
                if start < low {
                    pieces.push((start, low - 1));
                }
                if end > high {
                    pieces.push((high + 1, end));
                }
                pieces
            })
            .collect();
    }
    let mut result = Vec::new();
    for (mut start, end) in intervals {
        while start <= end {
            let aligned_bits = if start == 0 {
                32
            } else {
                (start as u32).trailing_zeros()
            };
            let remaining_bits = 63 - (end - start + 1).leading_zeros();
            let block_bits = aligned_bits.min(remaining_bits);
            result.push(format!(
                "{}/{}",
                Ipv4Addr::from(start as u32),
                32 - block_bits
            ));
            start += 1_u64 << block_bits;
        }
    }
    result
}

pub fn compile() -> PublicWebPolicy {
    let allowed_ips = allowed_ipv4();
    let document = json!({
        "version": 1,
        "filesystem_policy": {
            "include_workdir": true,
            "read_write": ["/dev/ptmx", "/dev/tty", "/dev/pts"]
        },
        "process": {"run_as_user": "1000", "run_as_group": "1000"},
        "network_policies": {
            "public_web": {
                "name": "public-web-read",
                "endpoints": [
                    {"allowed_ips": allowed_ips, "ports": [80, 443], "tls": "skip"},
                    {"host": "cloudflare-dns.com", "allowed_ips": allowed_ips, "ports": [80, 443], "tls": "skip"}
                ],
                "binaries": [{"path": "/usr/local/bin/decepticon-sandbox-web"}]
            }
        }
    });
    let canonical = python_canonical(&document).expect("static public web policy");
    let canonical_hash = format!("{:x}", Sha256::digest(canonical));
    let endpoints = ["", "cloudflare-dns.com"]
        .into_iter()
        .map(|host| NetworkEndpoint {
            host: host.into(),
            allowed_ips: allowed_ips.clone(),
            ports: vec![80, 443],
            tls: NetworkTlsMode::Skip as i32,
            ..Default::default()
        })
        .collect();
    let proto = SandboxPolicy {
        version: 1,
        filesystem: Some(FilesystemPolicy {
            include_workdir: true,
            read_write: vec!["/dev/ptmx".into(), "/dev/tty".into(), "/dev/pts".into()],
            ..Default::default()
        }),
        process: Some(ProcessPolicy {
            run_as_user: "1000".into(),
            run_as_group: "1000".into(),
        }),
        network_policies: HashMap::from([(
            "public_web".into(),
            NetworkPolicyRule {
                name: "public-web-read".into(),
                endpoints,
                binaries: vec![NetworkBinary {
                    path: "/usr/local/bin/decepticon-sandbox-web".into(),
                }],
            },
        )]),
        ..Default::default()
    };
    PublicWebPolicy {
        document,
        canonical_hash,
        proto,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_python_public_web_destinations_with_rust_binary() {
        let compiled = compile();
        let cidrs = allowed_ipv4();
        let python_policy: Value =
            serde_json::from_str(include_str!("../../fixtures/public_web_policy.json")).unwrap();
        let mut expected = python_policy;
        expected["network_policies"]["public_web"]["binaries"] =
            serde_json::json!([{"path": "/usr/local/bin/decepticon-sandbox-web"}]);
        assert_eq!(compiled.document, expected);
        assert_eq!(
            compiled.document["process"],
            serde_json::json!({"run_as_user": "1000", "run_as_group": "1000"})
        );
        assert_eq!(
            compiled
                .proto
                .process
                .as_ref()
                .map(|process| (process.run_as_user.as_str(), process.run_as_group.as_str())),
            Some(("1000", "1000"))
        );
        assert_eq!(
            compiled.document["network_policies"]["public_web"]["endpoints"][0]["allowed_ips"],
            serde_json::json!(cidrs)
        );
        assert_eq!(
            compiled.canonical_hash,
            "75ebf2a7ddffb1eec5ef426bda534963df196fe10403d790e2069e94fb0d2b79"
        );
        assert_eq!(cidrs.len(), 116);
        for forbidden in ["127.0.0.1", "169.254.169.254", "192.168.1.1", "198.19.0.1"] {
            let address: Ipv4Addr = forbidden.parse().unwrap();
            assert!(
                !cidrs
                    .iter()
                    .any(|cidr| cidr.parse::<ipnet::Ipv4Net>().unwrap().contains(&address))
            );
        }
        assert_eq!(
            compiled.proto.network_policies["public_web"]
                .endpoints
                .len(),
            2
        );
        assert_eq!(
            compiled.document["network_policies"]["public_web"]["name"],
            "public-web-read"
        );
    }
}
