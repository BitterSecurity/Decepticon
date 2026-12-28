//! Built-in subagent metadata from the Python entry-point registry.

use serde::Deserialize;
use std::sync::Arc;

use quantum_agent_harness::prelude::{BackendRef, CompiledSubAgent, Fail, Graph, ToolRef};

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct SubagentSpec {
    pub name: String,
    pub description: String,
    pub parent_agents: Vec<String>,
    pub bundle: Option<String>,
    pub priority: i32,
}

#[derive(Debug, Deserialize)]
pub struct Roster {
    pub source_commit: String,
    pub specs: Vec<SubagentSpec>,
}

pub fn builtin_roster() -> Roster {
    serde_json::from_str(include_str!("../role_roster.json"))
        .expect("built-in subagent roster is valid JSON")
}

/// Match the Python loader's parent/bundle filters and `(priority, name)` order.
/// Additional installed-package specs can be passed alongside the built-ins.
pub fn for_parent<'a>(
    specs: &'a [SubagentSpec],
    parent: &str,
    enabled_bundles: &[&str],
) -> Vec<&'a SubagentSpec> {
    let wildcard = enabled_bundles.is_empty() || enabled_bundles.contains(&"*");
    let mut matched: Vec<_> = specs
        .iter()
        .filter(|spec| {
            spec.parent_agents
                .iter()
                .any(|candidate| candidate == parent)
        })
        .filter(|spec| {
            wildcard
                || spec
                    .bundle
                    .as_deref()
                    .is_none_or(|bundle| enabled_bundles.contains(&bundle))
        })
        .collect();
    matched.sort_by(|left, right| {
        left.priority
            .cmp(&right.priority)
            .then_with(|| left.name.cmp(&right.name))
    });
    matched
}

/// These graph entry points use another agent's role contract.
pub fn graph_role(name: &str) -> &str {
    match name {
        "finding_verifier" => "verifier",
        "autohunt" => "soundwave",
        _ => name,
    }
}

pub fn has_workspace_verification(name: &str) -> bool {
    matches!(name, "verifier" | "finding_verifier")
}

/// Built-in roles whose Python factories declare `BASH_TOOLS`.
pub fn has_bash(name: &str) -> bool {
    matches!(
        name,
        "recon"
            | "scanner"
            | "osint_operator"
            | "phisher"
            | "exploit"
            | "supply_chain_operator"
            | "analyst"
            | "reverser"
            | "contract_auditor"
            | "mobile_operator"
            | "iot_operator"
            | "cloud_hunter"
            | "ad_operator"
            | "postexploit"
            | "wireless_operator"
            | "ics_operator"
            | "forensicator"
            | "finding_verifier"
            | "verifier"
            | "patcher"
            | "exploiter"
    )
}

fn has_open_web(name: &str) -> bool {
    matches!(name, "recon" | "analyst" | "phisher" | "osint_operator")
}

/// Defaults from the Python specialist factories. The coordinator's
/// environment-configured budget is applied separately.
pub fn default_step_budget(name: &str) -> Option<usize> {
    Some(match name {
        "recon" | "exploit" | "analyst" | "reverser" | "contract_auditor" | "cloud_hunter"
        | "ad_operator" => 1000,
        "postexploit" => 400,
        "phisher"
        | "supply_chain_operator"
        | "mobile_operator"
        | "iot_operator"
        | "ics_operator"
        | "forensicator" => 250,
        "osint_operator" | "wireless_operator" => 200,
        "finding_reporter" => 150,
        "finding_verifier" | "vulnresearch" | "verifier" | "scanner" | "detector" | "patcher"
        | "exploiter" => 2000,
        _ => return None,
    })
}

/// Tools that neither write nor open server files, for roles whose Python
/// factory declares them. The remaining tools of each bundle stay unattached.
fn read_only_tools(name: &str) -> Vec<ToolRef> {
    let (bundle, attached): (Vec<ToolRef>, &[&str]) = match name {
        "cloud_hunter" => return crate::cloud::tools(),
        "ad_operator" => return crate::ad::kerberos::tools(),
        "contract_auditor" => (
            crate::contracts::tools(),
            &[
                "solidity_scan",
                "foundry_reentrancy_test",
                "foundry_access_test",
                "foundry_flashloan_test",
            ],
        ),
        "reverser" => (
            crate::reversing::tools(),
            &["bin_symbols_report", "bin_ghidra_script", "bin_r2_script"],
        ),
        "supply_chain_operator" | "iot_operator" | "ics_operator" | "forensicator" => (
            crate::research::kg_compat::tools(),
            &["kg_query", "kg_neighbors", "kg_stats"],
        ),
        _ => return Vec::new(),
    };
    bundle
        .into_iter()
        .filter(|tool| attached.contains(&tool.name()))
        .collect()
}

pub fn standard_tools(
    name: &str,
    admitted_bash: &[ToolRef],
    admitted_web: &[ToolRef],
    admitted_browser: &[ToolRef],
    backend: &BackendRef,
) -> Vec<ToolRef> {
    if name == "exploit" {
        let mut tools = vec![
            crate::references::poc::tool(),
            crate::research::lookup::tool(),
            crate::references::payloads::tool(),
            crate::references::methodology::tool(),
        ];
        tools.extend_from_slice(admitted_bash);
        tools.extend(crate::research::noise::tools());
        tools.extend_from_slice(admitted_browser);
        return tools;
    }
    let mut tools = if name == "finding_reporter" {
        vec![
            crate::reporting::cvss::tool(),
            crate::reporting::quality::tool(backend.clone()),
        ]
    } else {
        read_only_tools(name)
    };
    if has_open_web(name) {
        // Keep the Python factories' relative order for the tools ported so far.
        if name == "analyst" {
            tools.extend_from_slice(admitted_web);
            tools.push(crate::reporting::hackerone::tool());
            tools.push(crate::reporting::bugcrowd::tool());
            tools.push(crate::reporting::executive::tool());
            tools.push(crate::reporting::timeline::tool());
            tools.push(crate::reporting::sarif::tool(backend.clone()));
            tools.extend(crate::reporting::retest::tools());
        }
        if name == "osint_operator" {
            tools.extend(crate::research::kg_compat::tools());
            tools.push(crate::research::lookup::tool());
        }
        tools.extend(crate::references::tools_for_role(name));
        if name != "analyst" {
            tools.extend_from_slice(admitted_web);
        }
        if has_bash(name) {
            tools.extend_from_slice(admitted_bash);
        }
        if name == "recon" {
            tools.extend(crate::research::noise::tools());
        }
        if matches!(name, "recon" | "osint_operator") {
            tools.extend_from_slice(admitted_browser);
        }
        return tools;
    }
    if has_bash(name) {
        tools.extend_from_slice(admitted_bash);
    }
    tools.extend(crate::attack_lookup::tools_for_role(name));
    tools.extend(crate::references::tools_for_role(name));
    if matches!(
        name,
        "exploit"
            | "supply_chain_operator"
            | "mobile_operator"
            | "iot_operator"
            | "ics_operator"
            | "forensicator"
            | "cloud_hunter"
    ) {
        tools.push(crate::research::lookup::tool());
    }
    if matches!(name, "finding_verifier" | "verifier") {
        tools.extend(crate::reporting::retest::tools());
        tools.extend_from_slice(admitted_browser);
    }
    tools
}

/// Select the tools of a built-in role. Plugin specialists keep their own
/// tool surface instead of inheriting the standard specialists' registry.
pub fn tools_for_role(
    name: &str,
    admitted_bash: &[ToolRef],
    admitted_web: &[ToolRef],
    admitted_browser: &[ToolRef],
    backend: &BackendRef,
) -> Vec<ToolRef> {
    match name {
        "detector" => vec![
            crate::research::lookup::tool(),
            crate::research::package::tool(),
        ],
        "patcher" => admitted_bash.to_vec(),
        "exploiter" => {
            let mut tools = vec![
                crate::references::poc::tool(),
                crate::research::lookup::tool(),
                crate::research::package::tool(),
                crate::references::payloads::tool(),
            ];
            tools.extend_from_slice(admitted_bash);
            tools
        }
        _ => standard_tools(name, admitted_bash, admitted_web, admitted_browser, backend),
    }
}

pub fn compile_standard_subagents(
    mut compile: impl FnMut(&SubagentSpec) -> Result<Graph, Fail>,
) -> Result<Vec<CompiledSubAgent>, Fail> {
    let roster = builtin_roster();
    compile_subagents_for_parent(&roster, "decepticon", "standard", &mut compile)
}

pub fn compile_subagents_for_parent(
    roster: &Roster,
    parent: &str,
    bundle: &str,
    mut compile: impl FnMut(&SubagentSpec) -> Result<Graph, Fail>,
) -> Result<Vec<CompiledSubAgent>, Fail> {
    for_parent(&roster.specs, parent, &[bundle])
        .into_iter()
        .map(|spec| {
            let graph = compile(spec)?;
            Ok(CompiledSubAgent::new(
                spec.name.clone(),
                spec.description.clone(),
                Arc::new(graph),
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use quantum_agent_harness::prelude::tool_fn;
    use serde_json::json;
    use std::collections::BTreeSet;

    #[test]
    fn standard_roster_covers_python_top_level_graph_ids() {
        let source: serde_json::Value =
            serde_json::from_str(include_str!("../../../langgraph.json")).unwrap();
        let expected: BTreeSet<_> = source["graphs"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        let roster = builtin_roster();
        let mut actual: BTreeSet<_> = for_parent(&roster.specs, "decepticon", &["standard"])
            .into_iter()
            .map(|spec| spec.name.as_str())
            .collect();
        actual.extend(["decepticon", "soundwave", "autohunt"]);
        assert_eq!(actual, expected);
    }

    #[test]
    fn builtins_match_python_entry_point_counts_and_dispatch_order() {
        let roster = builtin_roster();
        assert_eq!(roster.specs.len(), 23);
        let standard = for_parent(&roster.specs, "decepticon", &["standard"]);
        assert_eq!(standard.len(), 18);
        let names: Vec<_> = standard.iter().map(|spec| spec.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "recon",
                "osint_operator",
                "phisher",
                "exploit",
                "supply_chain_operator",
                "analyst",
                "reverser",
                "contract_auditor",
                "mobile_operator",
                "iot_operator",
                "cloud_hunter",
                "ad_operator",
                "postexploit",
                "wireless_operator",
                "ics_operator",
                "forensicator",
                "finding_reporter",
                "finding_verifier",
            ]
        );
        let plugin = for_parent(&roster.specs, "vulnresearch", &["standard", "plugins"]);
        let plugin_names: Vec<_> = plugin.iter().map(|spec| spec.name.as_str()).collect();
        assert_eq!(
            plugin_names,
            ["scanner", "detector", "verifier", "patcher", "exploiter"]
        );
        assert!(for_parent(&roster.specs, "decepticon", &["plugins"]).is_empty());
    }

    #[test]
    fn bundle_wildcard_and_plugin_specs_keep_stable_priority_order() {
        let mut specs = builtin_roster().specs;
        specs.push(SubagentSpec {
            name: "custom".into(),
            description: "External specialist".into(),
            parent_agents: vec!["decepticon".into()],
            bundle: Some("vendor".into()),
            priority: 10,
        });
        let standard = for_parent(&specs, "decepticon", &["standard"]);
        assert!(!standard.iter().any(|spec| spec.name == "custom"));
        let all = for_parent(&specs, "decepticon", &[]);
        assert_eq!(all[0].name, "custom");
        assert_eq!(all[1].name, "recon");
    }

    #[test]
    fn standard_role_graph_and_bash_selection_match_python_factories() {
        let roster = builtin_roster();
        let standard = for_parent(&roster.specs, "decepticon", &["standard"]);
        assert_eq!(
            standard.iter().filter(|spec| has_bash(&spec.name)).count(),
            17
        );
        assert!(!has_bash("finding_reporter"));
        assert!(!has_bash("decepticon"));
        assert_eq!(graph_role("finding_verifier"), "verifier");
        assert_eq!(graph_role("autohunt"), "soundwave");
        assert_eq!(graph_role("recon"), "recon");
        assert!(
            standard
                .iter()
                .all(|spec| default_step_budget(&spec.name).is_some())
        );
        assert_eq!(default_step_budget("finding_reporter"), Some(150));
        assert_eq!(default_step_budget("finding_verifier"), Some(2000));
        let backend: BackendRef = Arc::new(quantum_agent_harness::prelude::StateBackend);
        let web_tools: Vec<ToolRef> = ["web_search", "web_fetch"]
            .into_iter()
            .map(|name| {
                tool_fn(
                    name,
                    "fake web tool",
                    json!({"type":"object"}),
                    |_, _| async { Ok::<_, Fail>(json!("")) },
                )
                .into_ref()
            })
            .collect();
        for role in ["recon", "analyst", "phisher", "osint_operator"] {
            let selected = standard_tools(role, &[], &web_tools, &[], &backend);
            let names: Vec<_> = selected.iter().map(|tool| tool.name()).collect();
            assert!(
                names
                    .windows(2)
                    .any(|pair| pair == ["web_search", "web_fetch"]),
                "{role}"
            );
            assert_eq!(
                names.iter().filter(|name| **name == "web_search").count(),
                1
            );
            assert_eq!(names.iter().filter(|name| **name == "web_fetch").count(), 1);
        }
        for role in ["exploit", "finding_reporter", "decepticon"] {
            let selected = standard_tools(role, &[], &web_tools, &[], &backend);
            assert!(
                selected
                    .iter()
                    .all(|tool| !matches!(tool.name(), "web_search" | "web_fetch")),
                "{role}"
            );
        }
        let reporter_tools = standard_tools("finding_reporter", &[], &[], &[], &backend);
        assert_eq!(reporter_tools.len(), 5);
        assert_eq!(reporter_tools[0].name(), "cvss_score");
        assert_eq!(reporter_tools[1].name(), "check_finding_report");
        assert_eq!(reporter_tools[2].name(), "mitre_lookup_technique");
        assert_eq!(reporter_tools[3].name(), "mitre_lookup_tactic");
        assert_eq!(reporter_tools[4].name(), "mitre_lookup_group");
        let exploit_tools = standard_tools("exploit", &[], &[], &[], &backend);
        assert_eq!(
            exploit_tools
                .iter()
                .map(|tool| tool.name())
                .collect::<Vec<_>>(),
            [
                "cve_poc_lookup",
                "cve_lookup",
                "payload_search",
                "methodology_lookup",
                "set_noise_profile",
                "acquire_request_slot",
                "release_request_slot",
                "noise_status",
            ]
        );
        for role in [
            "exploit",
            "osint_operator",
            "supply_chain_operator",
            "mobile_operator",
            "iot_operator",
            "ics_operator",
            "forensicator",
            "cloud_hunter",
        ] {
            assert!(
                standard_tools(role, &[], &[], &[], &backend)
                    .iter()
                    .any(|tool| tool.name() == "cve_lookup"),
                "{role}"
            );
        }
        for role in ["recon", "phisher", "contract_auditor", "finding_reporter"] {
            assert!(
                standard_tools(role, &[], &[], &[], &backend)
                    .iter()
                    .all(|tool| tool.name() != "cve_lookup"),
                "{role}"
            );
        }
        for role in [
            "exploit",
            "phisher",
            "osint_operator",
            "supply_chain_operator",
            "mobile_operator",
            "iot_operator",
            "ics_operator",
            "forensicator",
            "wireless_operator",
        ] {
            assert!(
                standard_tools(role, &[], &[], &[], &backend)
                    .iter()
                    .any(|tool| tool.name() == "methodology_lookup"),
                "{role}"
            );
        }
        for role in ["recon", "finding_reporter", "decepticon"] {
            assert!(
                standard_tools(role, &[], &[], &[], &backend)
                    .iter()
                    .all(|tool| tool.name() != "methodology_lookup"),
                "{role}"
            );
        }
        for role in [
            "exploit",
            "phisher",
            "osint_operator",
            "supply_chain_operator",
            "mobile_operator",
            "iot_operator",
            "ics_operator",
            "forensicator",
        ] {
            assert!(
                standard_tools(role, &[], &[], &[], &backend)
                    .iter()
                    .any(|tool| tool.name() == "payload_search"),
                "{role}"
            );
        }
        for role in ["recon", "finding_reporter", "decepticon"] {
            assert!(
                standard_tools(role, &[], &[], &[], &backend)
                    .iter()
                    .all(|tool| tool.name() != "payload_search"),
                "{role}"
            );
        }
        let recon_tools = standard_tools("recon", &[], &[], &[], &backend);
        assert_eq!(
            recon_tools
                .iter()
                .map(|tool| tool.name())
                .collect::<Vec<_>>(),
            [
                "oneliner_search",
                "killchain_lookup",
                "set_noise_profile",
                "acquire_request_slot",
                "release_request_slot",
                "noise_status",
            ]
        );
        let analyst_references: Vec<_> = standard_tools("analyst", &[], &[], &[], &backend)
            .into_iter()
            .map(|tool| tool.name().to_owned())
            .collect();
        assert_eq!(
            analyst_references,
            [
                "report_hackerone",
                "report_bugcrowd_csv",
                "report_executive",
                "report_timeline",
                "report_sarif",
                "record_finding_retest",
                "get_finding_retest_status",
                "list_finding_retests",
                "ref_list",
                "ref_suggest",
                "ref_topic",
                "ref_fetch",
                "ref_status",
                "ref_grep",
                "payload_search",
                "payload_classes",
                "cve_poc_lookup",
                "h1_search",
                "oneliner_search",
                "killchain_lookup",
                "killchain_suggest",
                "methodology_lookup",
                "references_hydrate",
            ]
        );
    }

    #[test]
    fn read_only_tools_attach_only_to_their_python_roles() {
        const GRAPH_READS: &[&str] = &["kg_query", "kg_neighbors", "kg_stats"];
        let expected = |role: &str| -> &[&str] {
            match role {
                "cloud_hunter" => &[
                    "iam_policy_audit",
                    "s3_buckets_from_text",
                    "user_data_secrets",
                    "k8s_audit",
                    "tfstate_audit",
                    "metadata_endpoints",
                ],
                "contract_auditor" => &[
                    "solidity_scan",
                    "foundry_reentrancy_test",
                    "foundry_access_test",
                    "foundry_flashloan_test",
                ],
                "reverser" => &["bin_symbols_report", "bin_ghidra_script", "bin_r2_script"],
                "ad_operator" => &["kerberos_classify"],
                "supply_chain_operator" | "iot_operator" | "ics_operator" | "forensicator" => {
                    GRAPH_READS
                }
                "osint_operator" => &[
                    "kg_add_node",
                    "kg_add_edge",
                    "kg_query",
                    "kg_neighbors",
                    "kg_stats",
                ],
                _ => &[],
            }
        };
        let bundled: Vec<String> = [
            crate::cloud::tools(),
            crate::contracts::tools(),
            crate::reversing::tools(),
            crate::ad::tools(),
            crate::research::kg_compat::tools(),
        ]
        .iter()
        .flatten()
        .map(|tool| tool.name().to_owned())
        .collect();
        let backend: BackendRef = Arc::new(quantum_agent_harness::prelude::StateBackend);
        let roster = builtin_roster();
        assert_eq!(roster.specs.len(), 23);
        for role in roster.specs.iter().map(|spec| spec.name.as_str()).chain([
            "decepticon",
            "soundwave",
            "vulnresearch",
            "verifier",
        ]) {
            let selected = tools_for_role(role, &[], &[], &[], &backend);
            let names: Vec<_> = selected
                .iter()
                .map(|tool| tool.name())
                .filter(|name| bundled.iter().any(|bundled| bundled == name))
                .collect();
            assert_eq!(names, expected(role), "{role}");
        }
    }

    #[tokio::test]
    async fn attached_offline_tools_run_in_a_role_graph() {
        let policy = r#"{"Statement":{"Effect":"Allow","Action":"iam:PassRole"}}"#;
        let calls = [
            (
                "cloud_hunter",
                "iam_policy_audit",
                json!({"policy_json": policy}),
                "iam:PassRole primitive",
            ),
            (
                "contract_auditor",
                "solidity_scan",
                json!({"source": "require(tx.origin == owner);"}),
                "tx.origin",
            ),
            (
                "reverser",
                "bin_symbols_report",
                json!({"symbols": "strcpy"}),
                "strcpy",
            ),
            (
                "ad_operator",
                "kerberos_classify",
                json!({"hash_or_ticket": "$krb5tgs$23$*svc$CORP.LOCAL$spn*$ck$ci"}),
                "13100",
            ),
        ];
        let backend: BackendRef = Arc::new(quantum_agent_harness::prelude::StateBackend);
        for (role, tool, args, expected) in calls {
            let tools = tools_for_role(role, &[], &[], &[], &backend);
            let reply = crate::python_tool::parity::invoke_in_graph(tools, tool, args, None).await;
            assert!(reply.contains(expected), "{role}: {reply}");
        }
    }

    #[test]
    fn exploit_tools_match_python_factory_without_extra_killchain_tools() {
        let backend: BackendRef = Arc::new(quantum_agent_harness::prelude::StateBackend);
        let bash_tools: Vec<ToolRef> = ["bash", "bash_output", "bash_kill", "bash_status"]
            .into_iter()
            .map(|name| {
                tool_fn(
                    name,
                    "admitted tool",
                    json!({"type":"object"}),
                    |_, _| async { Ok::<_, Fail>(json!("")) },
                )
                .into_ref()
            })
            .collect();
        let selected = standard_tools("exploit", &bash_tools, &[], &[], &backend);
        assert_eq!(
            selected.iter().map(|tool| tool.name()).collect::<Vec<_>>(),
            [
                "cve_poc_lookup",
                "cve_lookup",
                "payload_search",
                "methodology_lookup",
                "bash",
                "bash_output",
                "bash_kill",
                "bash_status",
                "set_noise_profile",
                "acquire_request_slot",
                "release_request_slot",
                "noise_status",
            ]
        );
    }

    #[test]
    fn open_web_role_tools_keep_python_factory_order_for_ported_tools() {
        let backend: BackendRef = Arc::new(quantum_agent_harness::prelude::StateBackend);
        let stub = |name| {
            tool_fn(
                name,
                "admitted tool",
                json!({"type":"object"}),
                |_, _| async { Ok::<_, Fail>(json!("")) },
            )
            .into_ref()
        };
        let web_tools = [stub("web_search"), stub("web_fetch")];
        let bash_tools = [stub("bash_stub")];
        let cases: &[(&str, &[&str])] = &[
            (
                "recon",
                &[
                    "oneliner_search",
                    "killchain_lookup",
                    "web_search",
                    "web_fetch",
                    "bash_stub",
                    "set_noise_profile",
                    "acquire_request_slot",
                    "release_request_slot",
                    "noise_status",
                ],
            ),
            (
                "phisher",
                &[
                    "payload_search",
                    "methodology_lookup",
                    "killchain_lookup",
                    "web_search",
                    "web_fetch",
                    "bash_stub",
                ],
            ),
            (
                "osint_operator",
                &[
                    "kg_add_node",
                    "kg_add_edge",
                    "kg_query",
                    "kg_neighbors",
                    "kg_stats",
                    "cve_lookup",
                    "payload_search",
                    "methodology_lookup",
                    "web_search",
                    "web_fetch",
                    "bash_stub",
                ],
            ),
            (
                "analyst",
                &[
                    "web_search",
                    "web_fetch",
                    "report_hackerone",
                    "report_bugcrowd_csv",
                    "report_executive",
                    "report_timeline",
                    "report_sarif",
                    "record_finding_retest",
                    "get_finding_retest_status",
                    "list_finding_retests",
                    "ref_list",
                    "ref_suggest",
                    "ref_topic",
                    "ref_fetch",
                    "ref_status",
                    "ref_grep",
                    "payload_search",
                    "payload_classes",
                    "cve_poc_lookup",
                    "h1_search",
                    "oneliner_search",
                    "killchain_lookup",
                    "killchain_suggest",
                    "methodology_lookup",
                    "references_hydrate",
                    "bash_stub",
                ],
            ),
        ];
        for (role, expected) in cases {
            let selected = standard_tools(role, &bash_tools, &web_tools, &[], &backend);
            let names: Vec<_> = selected.iter().map(|tool| tool.name()).collect();
            assert_eq!(names.as_slice(), *expected, "{role}");
        }
    }

    #[test]
    fn admitted_browser_tools_follow_bash_only_for_python_browser_roles() {
        let backend: BackendRef = Arc::new(quantum_agent_harness::prelude::StateBackend);
        let stub = |name| {
            tool_fn(
                name,
                "admitted tool",
                json!({"type":"object"}),
                |_, _| async { Ok::<_, Fail>(json!("")) },
            )
            .into_ref()
        };
        let bash = [stub("bash_stub")];
        let browser = [stub("browser_navigate"), stub("browser_snapshot")];
        for role in [
            "recon",
            "osint_operator",
            "exploit",
            "finding_verifier",
            "verifier",
        ] {
            let selected = tools_for_role(role, &bash, &[], &browser, &backend);
            let names: Vec<_> = selected.iter().map(|tool| tool.name()).collect();
            assert_eq!(
                &names[names.len() - browser.len()..],
                ["browser_navigate", "browser_snapshot"],
                "{role}"
            );
            let bash_position = names
                .iter()
                .position(|name| *name == "bash_stub")
                .expect("bash");
            let browser_position = names
                .iter()
                .position(|name| *name == "browser_navigate")
                .expect("browser");
            assert!(bash_position < browser_position, "{role}");
        }
        for role in [
            "analyst",
            "phisher",
            "detector",
            "patcher",
            "exploiter",
            "finding_reporter",
        ] {
            let selected = tools_for_role(role, &bash, &[], &browser, &backend);
            assert!(
                selected
                    .iter()
                    .all(|tool| !tool.name().starts_with("browser_")),
                "{role}"
            );
        }
    }

    #[test]
    fn detector_uses_only_its_python_intelligence_tools() {
        let backend: BackendRef = Arc::new(quantum_agent_harness::prelude::StateBackend);
        let bash = vec![
            tool_fn(
                "bash",
                "admitted shell",
                json!({"type":"object"}),
                |_, _| async { Ok::<_, Fail>(json!("")) },
            )
            .into_ref(),
        ];
        let web = vec![
            tool_fn(
                "web_search",
                "public web",
                json!({"type":"object"}),
                |_, _| async { Ok::<_, Fail>(json!("")) },
            )
            .into_ref(),
        ];
        let selected = tools_for_role("detector", &bash, &web, &[], &backend);
        let names: Vec<_> = selected.iter().map(|tool| tool.name()).collect();
        assert_eq!(names, ["cve_lookup", "cve_by_package"]);
        assert!(!has_bash("detector"));
        assert_eq!(default_step_budget("detector"), Some(2000));
    }

    #[test]
    fn patcher_and_exploiter_keep_python_tool_order() {
        let backend: BackendRef = Arc::new(quantum_agent_harness::prelude::StateBackend);
        let bash_names = ["bash", "bash_output", "bash_kill", "bash_status"];
        let bash: Vec<ToolRef> = bash_names
            .into_iter()
            .map(|name| {
                tool_fn(
                    name,
                    "admitted shell",
                    json!({"type":"object"}),
                    |_, _| async { Ok::<_, Fail>(json!("")) },
                )
                .into_ref()
            })
            .collect();
        let web = vec![
            tool_fn(
                "web_search",
                "public web",
                json!({"type":"object"}),
                |_, _| async { Ok::<_, Fail>(json!("")) },
            )
            .into_ref(),
        ];
        let patcher = tools_for_role("patcher", &bash, &web, &[], &backend);
        assert_eq!(
            patcher.iter().map(|tool| tool.name()).collect::<Vec<_>>(),
            bash_names
        );
        let exploiter = tools_for_role("exploiter", &bash, &web, &[], &backend);
        assert_eq!(
            exploiter.iter().map(|tool| tool.name()).collect::<Vec<_>>(),
            [
                "cve_poc_lookup",
                "cve_lookup",
                "cve_by_package",
                "payload_search",
                "bash",
                "bash_output",
                "bash_kill",
                "bash_status",
            ]
        );
        for role in ["patcher", "exploiter"] {
            assert!(has_bash(role));
            assert_eq!(default_step_budget(role), Some(2000));
        }
    }
}
