//! Binary triage results as nodes: hardening gaps, secrets, imports and URLs.

use indexmap::IndexMap;
use quantum_agent_harness::prelude::{Fail, ToolRef};
use serde_json::{Map, Value, json};

use super::kg_graph::{GraphTool, Step, Store, graph_tool, neo4j_store};
use crate::python_call::Args;
use crate::python_file::{caught, path_text, python_path, read_bytes};
use crate::python_text::prefix;
use crate::reporting::kg::KnowledgeGraph;
use crate::reversing::binary::{BinaryInfo, identify_binary};
use crate::reversing::packer::{PackerVerdict, detect_packer};
use crate::reversing::strings::{ExtractedString, extract_strings, group_by_category};
use crate::reversing::symbols::{SymbolReport, summarize_symbols};

const TRIAGE: &str = "Triage a binary for exploit-relevant signals and persist graph entities.";
/// Python `MIN_STRING_LEN`.
const MIN_STRING_LENGTH: i64 = 4;

type Groups = IndexMap<&'static str, Vec<ExtractedString>>;

struct Triage {
    path: String,
    info: BinaryInfo,
    packer: PackerVerdict,
    groups: Groups,
    symbols: SymbolReport,
}

struct Issue {
    rule: &'static str,
    severity: &'static str,
    description: &'static str,
    extra: Value,
}

/// The import strings cut at every character that a symbol cannot have.
fn import_names(groups: &Groups) -> Vec<&str> {
    let in_symbol = |ch: char| ch.is_ascii_alphanumeric() || "_@.".contains(ch);
    group(groups, "import")
        .iter()
        .flat_map(|found| found.text.split(move |ch| !in_symbol(ch)))
        .filter(|name| !name.is_empty())
        .collect()
}

fn group<'a>(groups: &'a Groups, category: &str) -> &'a [ExtractedString] {
    groups.get(category).map_or(&[], Vec::as_slice)
}

impl Triage {
    fn new(path: &str, blob: &[u8], max_strings: i64) -> Result<Self, Fail> {
        let info = identify_binary(path)?;
        let packer = detect_packer(blob);
        let mut strings = extract_strings(blob, MIN_STRING_LENGTH)?;
        if max_strings > 0 {
            strings.truncate(usize::try_from(max_strings).unwrap_or(usize::MAX));
        }
        let groups = group_by_category(strings);
        let symbols = summarize_symbols(&import_names(&groups));
        Ok(Self {
            path: path_text(path),
            info,
            packer,
            groups,
            symbols,
        })
    }

    fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }

    fn hardening_issues(&self) -> Vec<Issue> {
        let checks = [
            (
                self.info.nx,
                "hardening.nx-disabled",
                "NX appears disabled; memory corruption is easier to weaponize.",
            ),
            (
                self.info.pie,
                "hardening.pie-disabled",
                "PIE appears disabled; ASLR entropy is reduced for code pointers.",
            ),
        ];
        checks
            .into_iter()
            .filter(|(enabled, _, _)| *enabled == Some(false))
            .map(|(_, rule, description)| Issue {
                rule,
                severity: "medium",
                description,
                extra: json!({}),
            })
            .collect()
    }

    fn secret_issue(&self) -> Option<Issue> {
        let secrets = group(&self.groups, "secret");
        let sample: Vec<_> = secrets
            .iter()
            .take(5)
            .map(|found| prefix(&found.text, 80))
            .collect();
        (!secrets.is_empty()).then(|| Issue {
            rule: "secrets.hardcoded",
            severity: "high",
            description: "Potential hardcoded secrets were found in binary strings.",
            extra: json!({"sample": sample}),
        })
    }

    fn execution_issue(&self) -> Option<Issue> {
        let symbols = &self.symbols;
        let unsafe_code = !symbols.dangerous_c.is_empty() || !symbols.dynamic_code.is_empty();
        (!symbols.command_exec.is_empty() && unsafe_code).then(|| Issue {
            rule: "rce.primitives",
            severity: if symbols.network.is_empty() {
                "high"
            } else {
                "critical"
            },
            description: "Binary imports command-execution primitives plus memory-unsafe APIs.",
            extra: json!({
                "command_exec": symbols.command_exec,
                "dangerous_c": symbols.dangerous_c,
                "dynamic_code": symbols.dynamic_code,
                "network": symbols.network,
            }),
        })
    }

    fn put_file(&self, graph: &mut KnowledgeGraph) -> String {
        let info = &self.info;
        graph.put(
            "SourceFile",
            &self.path,
            &format!("binary::{}", self.path),
            json!({
                "source": "binary-triage",
                "binary_format": info.format,
                "architecture": info.architecture,
                "bitness": info.bitness,
                "nx": info.nx,
                "pie": info.pie,
                "relro": info.relro,
                "canary": info.canary,
                "packed": self.packer.likely_packed,
                "entropy": self.packer.rounded_entropy(),
            }),
        )
    }

    fn put_issue(&self, graph: &mut KnowledgeGraph, file: &str, issue: Issue) -> Value {
        let mut props = json!({
            "scanner": "binary-triage",
            "rule_id": issue.rule,
            "severity": issue.severity,
            "description": issue.description,
            "file": self.path,
        });
        if let (Value::Object(props), Value::Object(extra)) = (&mut props, issue.extra) {
            props.extend(extra);
        }
        let id = graph.put(
            "Vulnerability",
            &format!("[binary:{}] {}", issue.rule, self.name()),
            &format!("binary::{}::{}", self.path, issue.rule),
            props,
        );
        graph.link(file, &id, "HAS_VULN", 0.6);
        json!({"id": id, "rule_id": issue.rule, "severity": issue.severity})
    }

    fn put_packed(&self, graph: &mut KnowledgeGraph, file: &str) {
        if !self.packer.likely_packed {
            return;
        }
        let id = graph.put(
            "Hypothesis",
            &format!("Packed binary candidate: {}", self.name()),
            &format!("binary-packed::{}", self.path),
            json!({
                "source": "binary-triage",
                "entropy": self.packer.rounded_entropy(),
                "signatures": self.packer.signatures,
                "notes": self.packer.notes,
            }),
        );
        graph.link(file, &id, "CONTAINS", 1.2);
    }

    /// Adds up to 25 URLs and returns how many.
    fn put_urls(&self, graph: &mut KnowledgeGraph, file: &str) -> usize {
        let urls = group(&self.groups, "url").iter().take(25);
        let count = urls.len();
        for found in urls {
            let text = &found.text;
            let url = graph.put(
                "URL",
                text,
                &format!("url::{text}"),
                json!({"source": "binary-triage", "offset": found.offset}),
            );
            let entry = graph.put(
                "Entrypoint",
                text,
                &format!("entrypoint::{text}"),
                json!({"source": "binary-triage"}),
            );
            graph.link(file, &url, "CONTAINS", 0.8);
            graph.link(&url, &entry, "EXPOSES", 0.7);
        }
        count
    }

    fn save(&self, graph: &mut KnowledgeGraph) -> Value {
        let file = self.put_file(graph);
        let created: Vec<_> = self
            .hardening_issues()
            .into_iter()
            .chain(self.secret_issue())
            .chain(self.execution_issue())
            .map(|issue| self.put_issue(graph, &file, issue))
            .collect();
        self.put_packed(graph, &file);
        let entrypoints = self.put_urls(graph, &file);
        let counts: Map<_, _> = self
            .groups
            .iter()
            .map(|(category, found)| ((*category).to_owned(), json!(found.len())))
            .collect();
        json!({
            "binary": self.info.to_json(),
            "packer": self.packer.to_json(),
            "string_category_counts": counts,
            "symbol_report": self.symbols.to_json(),
            "created_vulnerabilities": created,
            "entrypoints_added": entrypoints,
            "stats": graph.ordered_stats(),
        })
    }
}

fn triage_step(args: Args) -> Result<Step, Fail> {
    let path = args.required("path")?;
    let max_strings = args.integer("max_strings", 400)?;
    if !python_path(path).exists() {
        return Step::error(format!("file not found: {path}"));
    }
    let blob = match read_bytes(&python_path(path)) {
        Ok(blob) => blob,
        Err(error) => {
            let message = caught(error, &[])?;
            return Step::error(format!("failed to read binary: {message}"));
        }
    };
    let triage = Triage::new(path, &blob, max_strings)?;
    Step::change(move |graph| Ok(triage.save(graph)))
}

fn tools_with_store(store: &Store) -> Vec<ToolRef> {
    vec![graph_tool(
        store,
        GraphTool {
            name: "kg_triage_binary",
            description: TRIAGE,
            parameters: &[("path", None), ("max_strings", Some(json!(400)))],
            degrades: true,
            prepare: triage_step,
        },
    )]
}

/// Binary triage on the engagement graph. No role registers them.
pub fn tools() -> Vec<ToolRef> {
    tools_with_store(&neo4j_store())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::research::kg_graph::tests::{assert_replays, assert_runs_in_graph};

    #[tokio::test]
    async fn binary_triage_matches_recorded_python_calls() {
        assert_replays("kg_binary", tools_with_store).await;
        assert_runs_in_graph("kg_binary", tools_with_store).await;
    }
}
