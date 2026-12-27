//! Sanitizer crash records. `super::fuzz` has the other fuzzing tools.

use std::sync::LazyLock;

use quantum_agent_harness::prelude::{Fail, ToolRef};
use regex::Regex;
use serde_json::{Value, json};

use super::kg_graph::{GraphTool, Step, Store, graph_tool, neo4j_store};
use crate::python_call::Args;
use crate::python_text::{prefix, splitlines};
use crate::python_tool::strip;
use crate::python_value::text;
use crate::reporting::kg::KnowledgeGraph;

const ENGINES: [&str; 8] = [
    "libfuzzer",
    "afl++",
    "honggfuzz",
    "jazzer",
    "atheris",
    "cargo-fuzz",
    "go-fuzz",
    "boofuzz",
];

// ── Crashes ─────────────────────────────────────────────────────────────────

static ASAN_REPORT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)AddressSanitizer:\s+([\w\-]+).*?\n(SUMMARY:.*)").expect("valid regex")
});
static UBSAN_REPORT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"runtime error:\s+(.+)").expect("valid regex"));
static STACK_FRAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"#\d+\s+0x[0-9a-fA-F]+\s+in\s+([^\n]+)").expect("valid regex"));
static SOURCE_PLACE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"([/A-Za-z0-9_.\-]+\.(?:c|cc|cpp|h|hpp|rs|go|java|py)):([0-9]+)")
        .expect("valid regex")
});

struct Crash {
    sanitizer: &'static str,
    kind: String,
    summary: String,
    severity: &'static str,
    stack: Vec<String>,
    file: Option<String>,
    line: Value,
}

fn asan_severity(kind: &str) -> &'static str {
    match kind {
        "heap-buffer-overflow" | "stack-buffer-overflow" | "heap-use-after-free" => "critical",
        "undefined-behaviour" | "signed-integer-overflow" | "null-pointer-dereference" => "medium",
        _ => "high",
    }
}

impl Crash {
    fn parse(log: &str) -> Option<Self> {
        let mut crash = if let Some(found) = ASAN_REPORT.captures(log) {
            let kind = found[1].to_lowercase();
            let summary = splitlines(strip(&found[2]))[0].to_owned();
            Self {
                sanitizer: "ASan",
                severity: asan_severity(&kind),
                kind,
                summary,
                stack: Vec::new(),
                file: None,
                line: Value::Null,
            }
        } else {
            let found = UBSAN_REPORT.captures(log)?;
            Self {
                sanitizer: "UBSan",
                severity: "medium",
                kind: "undefined-behaviour".into(),
                summary: found[1].to_owned(),
                stack: Vec::new(),
                file: None,
                line: Value::Null,
            }
        };
        let frames = STACK_FRAME.captures_iter(log).take(15);
        crash.stack = frames.map(|frame| strip(&frame[1]).to_owned()).collect();
        if let Some(place) = SOURCE_PLACE.captures(log) {
            crash.file = Some(place[1].to_owned());
            // Python integers have no upper limit.
            let digits = match place[2].trim_start_matches('0') {
                "" => "0",
                digits => digits,
            };
            crash.line = serde_json::from_str(digits).unwrap_or(Value::Null);
        }
        Some(crash)
    }

    fn record(&self, graph: &mut KnowledgeGraph, engine: &str) -> String {
        let (kind, line) = (&self.kind, text(&self.line));
        let file = self.file.as_deref().unwrap_or("None");
        let vuln = graph.put(
            "Vulnerability",
            &format!("[{}:{kind}] {}", self.sanitizer, prefix(&self.summary, 80)),
            &format!("crash::{engine}::{file}::{line}::{kind}"),
            json!({
                "severity": self.severity,
                "sanitizer": self.sanitizer,
                "crash_kind": kind,
                "summary": self.summary,
                "stack": self.stack,
                "engine": engine,
                "source": "fuzzer",
            }),
        );
        if self.file.is_some() {
            let label = if line == "0" {
                file.to_owned()
            } else {
                format!("{file}:{line}")
            };
            let props = json!({"file": file, "start_line": self.line});
            let place = graph.put("CodeLocation", &label, &format!("{file}::{line}"), props);
            graph.link(&vuln, &place, "DEFINED_IN", 1.0);
        }
        vuln
    }
}

fn crash_step(args: Args) -> Result<Step, Fail> {
    let log = args.required("log")?;
    let engine = args.required("engine")?.to_owned();
    if !ENGINES.contains(&engine.as_str()) {
        return Step::error(format!("unknown engine: {engine}"));
    }
    let Some(crash) = Crash::parse(log) else {
        return Step::error("no ASan/UBSan signature found in log");
    };
    Step::change(move |graph| {
        let vuln = crash.record(graph, &engine);
        Ok(json!({
            "vuln_id": vuln,
            "severity": crash.severity,
            "sanitizer": crash.sanitizer,
            "kind": crash.kind,
            "file": crash.file,
            "line": crash.line,
            "stack_depth": crash.stack.len(),
        }))
    })
}

// ── Tools ───────────────────────────────────────────────────────────────────

const RECORD_CRASH: &str = r"Parse an ASan/UBSan log, extract the crash, and persist it as a vuln.

WHEN TO USE: Immediately after a fuzzer reports a crash. Paste the
last ~1K lines of sanitizer output as ``log``. The parser extracts
the crash kind (heap-buffer-overflow, double-free, etc.), severity,
file:line, and the first 15 stack frames, then writes a Vulnerability
+ CodeLocation pair into the graph.

Args:
    log: Raw sanitizer output from the fuzzer run.
    engine: Fuzzer engine that produced the crash.

Returns:
    JSON record of the parsed crash or an error if no crash signature
    was recognised.";

fn tools_with_store(store: &Store) -> Vec<ToolRef> {
    vec![graph_tool(
        store,
        GraphTool {
            name: "fuzz_record_crash",
            description: RECORD_CRASH,
            parameters: &[("log", None), ("engine", None)],
            degrades: false,
            prepare: crash_step,
        },
    )]
}

/// Fuzzing helpers. No role registers them.
pub fn tools() -> Vec<ToolRef> {
    tools_with_store(&neo4j_store())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::research::kg_graph::tests::{assert_replays, assert_runs_in_graph};

    /// The recorded calls also cover `fuzz_classify`, which needs no graph.
    fn fuzz_tools(store: &Store) -> Vec<ToolRef> {
        let mut tools = vec![crate::research::fuzz::fuzz_classify::tool()];
        tools.extend(tools_with_store(store));
        tools
    }

    #[tokio::test]
    async fn fuzz_tools_match_recorded_python_calls() {
        assert_replays("kg_fuzz", fuzz_tools).await;
        assert_runs_in_graph("kg_fuzz", fuzz_tools).await;
    }
}
