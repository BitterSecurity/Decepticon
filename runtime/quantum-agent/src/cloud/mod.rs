//! Offline cloud audit tools: IAM policies, bucket names, user-data secrets,
//! Kubernetes manifests, Terraform state and metadata endpoints.

mod aws;
mod k8s;
mod metadata;
mod terraform;

use std::path::Path;

use quantum_agent_harness::prelude::{Fail, ToolRef};
use serde_json::{Map, Value, json};

use crate::python_tool::{pretty, python_error, python_tool, text_arg};

fn call(name: &str, _: Option<&Path>, args: &Map<String, Value>) -> Result<String, Fail> {
    let text = |name| text_arg(args, name, "");
    let reply = match name {
        "iam_policy_audit" => json!(aws::analyze_iam_policy(text("policy_json"))?),
        "s3_buckets_from_text" => {
            let buckets = aws::scan_bucket_names(text("text"))?;
            json!({"count": buckets.len(), "buckets": buckets})
        }
        "user_data_secrets" => {
            let hits = aws::scan_user_data(text("text"))?;
            json!({"count": hits.len(), "hits": hits})
        }
        "k8s_audit" => json!(k8s::analyze_k8s_manifest(text("manifest_json"))?),
        "tfstate_audit" => terraform::analyze_tfstate(text("tfstate_json"))?,
        "metadata_endpoints" => metadata::endpoints(text("provider")),
        _ => return Err(python_error("ValueError", format!("unknown tool: {name}"))),
    };
    Ok(pretty(&reply))
}

pub fn tools() -> Vec<ToolRef> {
    vec![
        python_tool(
            "iam_policy_audit",
            "Audit an AWS IAM policy JSON for privilege escalation primitives.\n\nFlags the Rhino Security Labs canonical privesc paths plus wildcard\naction/resource pairs.",
            &[("policy_json", None)],
            call,
        ),
        python_tool(
            "s3_buckets_from_text",
            "Extract S3 bucket names referenced anywhere in ``text``.\n\nCovers ``s3://bucket``, ``bucket.s3.amazonaws.com`` virtual-hosted,\nand ``s3.amazonaws.com/bucket`` path-style. Agent follow-up:\nenumerate each for public listing / dangling CNAME / misconfig.",
            &[("text", None)],
            call,
        ),
        python_tool(
            "user_data_secrets",
            "Scan EC2 user-data (or any cloud-init) for embedded secrets.",
            &[("text", None)],
            call,
        ),
        python_tool(
            "k8s_audit",
            "Audit a Kubernetes manifest (pre-parsed JSON) for escape primitives.\n\nFlags: hostNetwork/PID/IPC, hostPath to / or docker.sock, privileged\ncontainers, dangerous caps (SYS_ADMIN, NET_ADMIN, ...), wildcard RBAC\nrules, plaintext env secrets.",
            &[("manifest_json", None)],
            call,
        ),
        python_tool(
            "tfstate_audit",
            "Audit a Terraform state file for plaintext secrets and sensitive outputs.",
            &[("tfstate_json", None)],
            call,
        ),
        python_tool(
            "metadata_endpoints",
            "Return the canonical cloud metadata endpoint catalogue.\n\nPass a provider filter (aws / gcp / azure / oracle / alibaba /\ndigitalocean / kubernetes) to narrow the list.",
            &[("provider", Some(json!("")))],
            call,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::python_tool::parity;

    #[test]
    fn cloud_tools_match_recorded_python_calls() {
        parity::assert_matches(
            include_str!("../../fixtures/parity/cloud.json"),
            &tools(),
            call,
        );
    }

    #[test]
    fn replies_match_python_text_exactly() {
        let recorded = include_str!("../../fixtures/parity-units/cloud.json");
        crate::python_text::parity::assert_replies(recorded, |name, args| call(name, None, args));
    }

    #[tokio::test]
    async fn graph_call_audits_a_policy() {
        let policy = r#"{"Statement":{"Effect":"Allow","Action":"iam:PassRole"}}"#;
        let args = json!({"policy_json": policy});
        let reply = parity::invoke_in_graph(tools(), "iam_policy_audit", args, None).await;
        assert!(reply.contains("iam:PassRole primitive"), "{reply}");
    }
}
