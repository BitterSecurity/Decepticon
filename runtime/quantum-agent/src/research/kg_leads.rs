//! TLS findings and recovered credentials, as graph nodes.

use std::sync::LazyLock;

use quantum_agent_harness::prelude::{Fail, ToolRef};
use regex::Regex;
use serde_json::{Map, Value, json};

use super::kg_graph::{GraphTool, Prepare, Step, Store, graph_tool, neo4j_store};
use super::kg_kali::json_report;
use super::kg_recon::{host_node, missing_file};
use crate::python_call::Args;
use crate::python_file::{python_path, read_text_lossy};
use crate::python_text::{prefix, splitlines};
use crate::python_tool::strip;
use crate::python_value::{first_given, given, text, text_or_empty};
use crate::reporting::kg::KnowledgeGraph;

static CME_SUCCESS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\[\+\].*?([A-Za-z0-9._-]+)[\\/]([A-Za-z0-9._-]+):(\S+)").expect("valid regex")
});
static CME_ADMIN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\(Pwn3d!?\)").expect("valid regex"));

// ── testssl ─────────────────────────────────────────────────────────────────

struct Testssl {
    rows: Vec<Map<String, Value>>,
    target: String,
}

fn objects(items: &[Value]) -> impl Iterator<Item = Map<String, Value>> + '_ {
    items.iter().filter_map(Value::as_object).cloned()
}

impl Testssl {
    /// Reads the plain list and the newer `{"scanResult": [...]}` report.
    fn read(report: &Value) -> Self {
        let stated = |map| {
            let target = text_or_empty(first_given(map, &["targetHost", "target"]));
            strip(&target).to_owned()
        };
        let mut read = Self {
            rows: Vec::new(),
            target: String::new(),
        };
        match report {
            Value::Array(rows) => read.rows.extend(objects(rows)),
            Value::Object(envelope) => {
                read.target = stated(envelope);
                let results = envelope.get("scanResult").and_then(Value::as_array);
                for entry in results.into_iter().flatten().filter_map(Value::as_object) {
                    if read.target.is_empty() {
                        read.target = stated(entry);
                    }
                    let section = first_given(entry, &["vulnerabilities", "serverDefaults"]);
                    if let Some(Value::Array(rows)) = section {
                        read.rows.extend(objects(rows));
                    }
                }
            }
            _ => {}
        }
        read
    }
}

/// The severity of a finding worth a node; lower ones give `None`.
fn testssl_severity(row: &Map<String, Value>) -> Option<&'static str> {
    match text_or_empty(given(row, "severity"))
        .to_uppercase()
        .as_str()
    {
        "CRITICAL" => Some("critical"),
        "HIGH" => Some("high"),
        "MEDIUM" => Some("medium"),
        _ => None,
    }
}

fn testssl_change(graph: &mut KnowledgeGraph, rows: &[Map<String, Value>], host: &str) -> Value {
    let host_id = (!host.is_empty()).then(|| {
        let bare = host.split(':').next().unwrap_or(host).to_lowercase();
        let props = json!({"source": "testssl"});
        host_node(graph, &bare, &format!("host::{bare}"), props)
    });
    let scope = if host.is_empty() { "unscoped" } else { host };
    let (mut vulns, mut linked) = (0, 0);
    for row in rows {
        let Some(severity) = testssl_severity(row) else {
            continue;
        };
        let rule = given(row, "id").map_or_else(|| "testssl.finding".into(), text);
        let finding = text_or_empty(given(row, "finding"));
        let finding = strip(&finding);
        let vuln = graph.put(
            "Vulnerability",
            &format!("[testssl:{rule}] {}", prefix(finding, 80)),
            &format!("testssl::{scope}::{rule}::{}", prefix(finding, 48)),
            json!({
                "scanner": "testssl",
                "rule_id": rule,
                "severity": severity,
                "description": finding,
                "target": host,
            }),
        );
        vulns += 1;
        if let Some(host_id) = &host_id {
            graph.link(host_id, &vuln, "HAS_VULN", 0.6);
            linked += 1;
        }
    }
    json!({
        "vulns_added": vulns,
        "linked_to_host": linked,
        "host": host,
        "stats": graph.ordered_stats(),
    })
}

fn testssl_step(args: Args) -> Result<Step, Fail> {
    let path = args.required("path")?.to_owned();
    let target = args.text("target", "")?;
    if let Some(missing) = missing_file(&path) {
        return missing;
    }
    let report = match json_report(&path, "testssl")? {
        Ok(report) => Testssl::read(&report),
        Err(reply) => return Ok(reply),
    };
    let host = if target.is_empty() {
        &report.target
    } else {
        target
    };
    let host = strip(host).to_owned();
    Step::change(move |graph| Ok(testssl_change(graph, &report.rows, &host)))
}

// ── Credentials ─────────────────────────────────────────────────────────────

/// Adds the credential of one `[+]` line; gives whether it is an admin.
fn cme_line(graph: &mut KnowledgeGraph, line: &str, protocol: &str, target: &str) -> Option<bool> {
    let found = CME_SUCCESS.captures(line)?;
    let (domain, secret) = (&found[1], &found[3]);
    let account = format!("{domain}\\{}", &found[2]);
    let admin = CME_ADMIN.is_match(line);
    let ntlm = secret.contains(':') && secret.chars().count() >= 32;
    let credential = graph.put(
        "Credential",
        &account,
        &format!("cred::{account}"),
        json!({
            "source": "crackmapexec",
            "protocol": protocol,
            "target": target,
            "secret_type": if ntlm { "ntlm" } else { "password" },
            "admin": admin,
        }),
    );
    let user = graph.put(
        "User",
        &account,
        &format!("user::{account}"),
        json!({"source": "crackmapexec", "domain": domain}),
    );
    graph.link(&credential, &user, "AUTHENTICATES_TO", 0.5);
    Some(admin)
}

fn crackmapexec_step(args: Args) -> Result<Step, Fail> {
    let path = args.required("path")?;
    let protocol = args.text("protocol", "smb")?.to_owned();
    let target = args.text("target", "")?.to_owned();
    if let Some(missing) = missing_file(path) {
        return missing;
    }
    let log = read_text_lossy(&python_path(path))?;
    Step::change(move |graph| {
        let (mut credentials, mut admins) = (0, 0);
        for line in splitlines(&log) {
            if let Some(admin) = cme_line(graph, line, &protocol, &target) {
                credentials += 1;
                admins += usize::from(admin);
            }
        }
        Ok(json!({
            "creds_added": credentials,
            "admin_creds_added": admins,
            "stats": graph.ordered_stats(),
        }))
    })
}

/// Adds one `$krb5asrep$23$USER@DOMAIN:SALT$TIMESTAMP` line.
fn asrep_line(graph: &mut KnowledgeGraph, line: &str, default_domain: &str) -> bool {
    let fields: Vec<_> = line.splitn(5, '$').collect();
    if !line.starts_with("$krb5asrep$") || fields.len() < 5 {
        return false;
    }
    let account = fields[3].split(':').next().unwrap_or("");
    let (user, domain) = account.split_once('@').unwrap_or((account, default_domain));
    let label = if domain.is_empty() {
        user.to_owned()
    } else {
        format!("{domain}\\{user}")
    };
    graph.put(
        "Credential",
        &label,
        &format!("cred-asrep::{label}"),
        json!({
            "source": "impacket-GetNPUsers",
            "secret_type": "krb5asrep",
            "hashcat_mode": 18200,
            "hash": line,
        }),
    );
    true
}

fn asrep_step(args: Args) -> Result<Step, Fail> {
    let path = args.required("path")?.to_owned();
    let domain = args.text("domain", "")?.to_owned();
    if let Some(missing) = missing_file(&path) {
        return missing;
    }
    Step::change(move |graph| {
        let mut added = 0;
        for line in splitlines(&read_text_lossy(&python_path(&path))?) {
            added += usize::from(asrep_line(graph, strip(line), &domain));
        }
        Ok(json!({"asrep_hashes_added": added, "stats": graph.ordered_stats()}))
    })
}

// ── Tools ───────────────────────────────────────────────────────────────────

const TESTSSL: &str = r"Ingest testssl.sh JSON output as TLS vulnerability nodes.

testssl.sh emits an array of findings with ``id``, ``severity``,
``finding`` fields. We map the severity labels onto the graph's
``Severity`` enum and create a VULNERABILITY node per HIGH/CRIT
finding, linked to a HOST node derived from ``target`` (``host`` or
``host:port``) so the chain planner can follow testssl findings.

If ``target`` is empty, we try to read it from the testssl JSON
envelope (``targetHost``/``target``). Vulnerability nodes are still
created when no host is resolvable, but they won't participate in
attack-chain traversal — prefer to pass ``target`` explicitly.";
const CRACKMAPEXEC: &str = r"Ingest a crackmapexec / netexec log file as credential leads.

CME log format is loose, so we use line regexes to find ``[+]``
success rows carrying ``DOMAIN\user:pass`` or NTLM hashes, then
create ``CREDENTIAL`` nodes + optional ``USER`` nodes in the graph.";
const ASREP_HASHES: &str = r"Ingest an ``impacket-GetNPUsers`` output file as credential leads.

AS-REP hashes look like ``$krb5asrep$23$user@DOMAIN:...``. Each
line creates a CREDENTIAL node tagged for hashcat mode 18200.";

fn tools_with_store(store: &Store) -> Vec<ToolRef> {
    let option = |name, default: &str| (name, Some(json!(default)));
    let path = ("path", None);
    let tool = |name, description, parameters: &[_], prepare: Prepare| {
        graph_tool(
            store,
            GraphTool {
                name,
                description,
                parameters,
                degrades: true,
                prepare,
            },
        )
    };
    vec![
        tool(
            "kg_ingest_testssl",
            TESTSSL,
            &[path.clone(), option("target", "")],
            testssl_step,
        ),
        tool(
            "kg_ingest_crackmapexec",
            CRACKMAPEXEC,
            &[
                path.clone(),
                option("protocol", "smb"),
                option("target", ""),
            ],
            crackmapexec_step,
        ),
        tool(
            "kg_ingest_asrep_hashes",
            ASREP_HASHES,
            &[path.clone(), option("domain", "")],
            asrep_step,
        ),
    ]
}

/// Ingesters for TLS findings and credentials on the engagement graph. No role registers them.
pub fn tools() -> Vec<ToolRef> {
    tools_with_store(&neo4j_store())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::research::kg_graph::tests::{assert_replays, assert_runs_in_graph};

    #[tokio::test]
    async fn tls_and_credential_reports_match_recorded_python_calls() {
        assert_replays("kg_leads", tools_with_store).await;
        assert_runs_in_graph("kg_leads", tools_with_store).await;
    }
}
