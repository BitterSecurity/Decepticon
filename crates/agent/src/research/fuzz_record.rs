//! Unattached Quantum port of Python `fuzz_record_crash`.
//!
//! Role inventories do not register this tool. Callers inject an engagement
//! graph store. The parser matches the Python ASan/UBSan regular expressions.

use std::sync::{Arc, LazyLock};

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;
use regex::Regex;
use serde_json::{Map, Value, json};

use super::Engine;
use crate::research::kg_compat::{
    EnrichEdge, EnrichNode, EnrichmentGraph, enrich_node_id, enrichment_engagement,
    live_enrichment_graph,
};

const TOOL: &str = "fuzz_record_crash";
const MAX_STACK_FRAMES: usize = 15;
const LABEL_SUMMARY_CHARS: usize = 80;
const PYTHON_MAX_INT_DIGITS: usize = 4300;
const DOC: &str = "Parse an ASan/UBSan log, extract the crash, and persist it as a vuln.\n\nWHEN TO USE: Immediately after a fuzzer reports a crash. Paste the\nlast ~1K lines of sanitizer output as ``log``. The parser extracts\nthe crash kind (heap-buffer-overflow, double-free, etc.), severity,\nfile:line, and the first 15 stack frames, then writes a Vulnerability\n+ CodeLocation pair into the graph.\n\nArgs:\n    log: Raw sanitizer output from the fuzzer run.\n    engine: Fuzzer engine that produced the crash.\n\nReturns:\n    JSON record of the parsed crash or an error if no crash signature\n    was recognised.";

const PY_SPACE: &str = r"[\s\x1c-\x1f]";

static ASAN_SUMMARY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?s)AddressSanitizer:{PY_SPACE}+(?P<kind>[\p{{L}}\p{{N}}_\-]+).*?\n(?P<summary>SUMMARY:.*)"
    ))
    .expect("asan regex")
});
static UBSAN_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"runtime error:{PY_SPACE}+(?P<summary>.+)")).expect("ubsan regex")
});
static STACK_FRAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"#\d+{PY_SPACE}+0x[0-9a-fA-F]+{PY_SPACE}+in{PY_SPACE}+(?P<frame>[^\n]+)"
    ))
    .expect("frame regex")
});
static LOC_HINT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?P<file>[/A-Za-z0-9_.\-]+\.(?:c|cc|cpp|h|hpp|rs|go|java|py)):(?P<line>\d+)")
        .expect("location regex")
});

#[derive(Clone, Debug, PartialEq)]
struct Crash {
    sanitizer: &'static str,
    kind: String,
    summary: String,
    severity: &'static str,
    stack: Vec<String>,
    file: Option<String>,
    line: Option<String>,
}

fn severity_for(kind: &str) -> &'static str {
    match kind {
        "heap-buffer-overflow" | "stack-buffer-overflow" | "heap-use-after-free" => "critical",
        "double-free" | "negative-size-param" => "high",
        "undefined-behaviour" | "signed-integer-overflow" | "null-pointer-dereference" => "medium",
        _ => "high",
    }
}

fn first_line(text: &str) -> &str {
    text.split([
        '\n', '\r', '\u{000b}', '\u{000c}', '\u{001c}', '\u{001d}', '\u{001e}', '\u{0085}',
        '\u{2028}', '\u{2029}',
    ])
    .next()
    .unwrap_or_default()
}

fn python_isspace(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '\u{001c}'..='\u{001f}')
}

fn python_strip(text: &str) -> &str {
    text.trim_matches(python_isspace)
}

const ND_ZEROS: &[u32] = &[
    0x0030, 0x0660, 0x06F0, 0x07C0, 0x0966, 0x09E6, 0x0A66, 0x0AE6, 0x0B66, 0x0BE6, 0x0C66, 0x0CE6,
    0x0D66, 0x0DE6, 0x0E50, 0x0ED0, 0x0F20, 0x1040, 0x1090, 0x17E0, 0x1810, 0x1946, 0x19D0, 0x1A80,
    0x1A90, 0x1B50, 0x1BB0, 0x1C40, 0x1C50, 0xA620, 0xA8D0, 0xA900, 0xA9D0, 0xA9F0, 0xAA50, 0xABF0,
    0xFF10, 0x104A0, 0x10D30, 0x11066, 0x110F0, 0x11136, 0x111D0, 0x112F0, 0x11450, 0x114D0,
    0x11650, 0x116C0, 0x11730, 0x118E0, 0x11950, 0x11C50, 0x11D50, 0x11DA0, 0x11F50, 0x16A60,
    0x16AC0, 0x16B50, 0x1D7CE, 0x1D7D8, 0x1D7E2, 0x1D7EC, 0x1D7F6, 0x1E140, 0x1E2F0, 0x1E4F0,
    0x1E950, 0x1FBF0,
];

fn decimal_digit(ch: char) -> Option<u32> {
    let cp = ch as u32;
    ND_ZEROS
        .iter()
        .copied()
        .find(|zero| cp >= *zero && cp < *zero + 10)
        .map(|zero| cp - zero)
}

fn normalize_line(digits: &str) -> Option<String> {
    let mut ascii = String::with_capacity(digits.len());
    for ch in digits.chars() {
        ascii.push(char::from_digit(decimal_digit(ch)?, 10)?);
    }
    let trimmed = ascii.trim_start_matches('0');
    Some(if trimmed.is_empty() {
        "0".to_owned()
    } else {
        trimmed.to_owned()
    })
}

fn python_int_digit_limit(digits: &str) -> Result<(), Fail> {
    let count = digits.chars().count();
    if count > PYTHON_MAX_INT_DIGITS {
        Err(Fail::Py(
            "ValueError",
            format!(
                "Exceeds the limit ({PYTHON_MAX_INT_DIGITS} digits) for integer string conversion: value has {count} digits; use sys.set_int_max_str_digits() to increase the limit"
            ),
        ))
    } else {
        Ok(())
    }
}

fn parse_location(log: &str) -> Result<Option<(String, String)>, Fail> {
    let Some(found) = LOC_HINT.captures(log) else {
        return Ok(None);
    };
    python_int_digit_limit(&found["line"])?;
    Ok(normalize_line(&found["line"]).map(|line| (found["file"].to_owned(), line)))
}

fn json_line(line: &Option<String>) -> Value {
    match line {
        Some(digits) => serde_json::from_str(digits).unwrap_or(Value::Null),
        None => Value::Null,
    }
}

fn stack_frames(log: &str) -> Vec<String> {
    STACK_FRAME
        .captures_iter(log)
        .take(MAX_STACK_FRAMES)
        .map(|found| python_strip(&found["frame"]).to_owned())
        .collect()
}

fn parse_asan(log: &str) -> Result<Option<Crash>, Fail> {
    if let Some(found) = ASAN_SUMMARY.captures(log) {
        let kind = found["kind"].to_lowercase();
        let location = parse_location(log)?;
        return Ok(Some(Crash {
            sanitizer: "ASan",
            severity: severity_for(&kind),
            summary: first_line(python_strip(&found["summary"])).to_owned(),
            stack: stack_frames(log),
            file: location.as_ref().map(|(file, _)| file.clone()),
            line: location.map(|(_, line)| line),
            kind,
        }));
    }
    let Some(found) = UBSAN_LINE.captures(log) else {
        return Ok(None);
    };
    let location = parse_location(log)?;
    Ok(Some(Crash {
        sanitizer: "UBSan",
        kind: "undefined-behaviour".to_owned(),
        summary: found["summary"].to_owned(),
        severity: "medium",
        stack: stack_frames(log),
        file: location.as_ref().map(|(file, _)| file.clone()),
        line: location.map(|(_, line)| line),
    }))
}

fn python_none(value: Option<&str>) -> String {
    value.unwrap_or("None").to_owned()
}

fn vulnerability_node(crash: &Crash, engine: Engine) -> EnrichNode {
    let summary: String = crash.summary.chars().take(LABEL_SUMMARY_CHARS).collect();
    let file = python_none(crash.file.as_deref());
    let line = crash.line.clone().unwrap_or_else(|| "None".to_owned());
    EnrichNode {
        kind: "Vulnerability".into(),
        label: format!("[{}:{}] {summary}", crash.sanitizer, crash.kind),
        key: format!("crash::{}::{file}::{line}::{}", engine.value(), crash.kind),
        props: Map::from_iter([
            ("severity".into(), json!(crash.severity)),
            ("sanitizer".into(), json!(crash.sanitizer)),
            ("crash_kind".into(), json!(crash.kind)),
            ("summary".into(), json!(crash.summary)),
            ("stack".into(), json!(crash.stack)),
            ("engine".into(), json!(engine.value())),
            ("source".into(), json!("fuzzer")),
        ]),
    }
}

fn location_node(file: &str, line: Option<&str>) -> EnrichNode {
    let label = match line {
        Some(line) if line != "0" => format!("{file}:{line}"),
        _ => file.to_owned(),
    };
    let line_key = line.unwrap_or("None");
    EnrichNode {
        kind: "CodeLocation".into(),
        label,
        key: format!("{file}::{line_key}"),
        props: Map::from_iter([
            ("file".into(), json!(file)),
            ("start_line".into(), json_line(&line.map(str::to_owned))),
        ]),
    }
}

async fn record_crash(
    graph: &dyn EnrichmentGraph,
    engagement: &str,
    crash: &Crash,
    engine: Engine,
) -> Result<String, String> {
    let vuln = vulnerability_node(crash, engine);
    graph.upsert_node(engagement, &vuln).await?;
    let vuln_id = enrich_node_id(&vuln.kind, &vuln.key);
    if let Some(file) = crash.file.as_deref() {
        let location = location_node(file, crash.line.as_deref());
        graph.upsert_node(engagement, &location).await?;
        graph
            .upsert_edge(
                engagement,
                &EnrichEdge {
                    src: vuln_id.clone(),
                    dst: enrich_node_id(&location.kind, &location.key),
                    kind: "DEFINED_IN".into(),
                    weight: 1.0,
                },
            )
            .await?;
    }
    Ok(vuln_id)
}

fn graph_fail(error: String) -> Fail {
    if error.starts_with("KGStore missing required env vars") {
        Fail::Py("KGStoreConfigError", error)
    } else {
        Fail::Py("KGStoreUnavailableError", error)
    }
}

async fn fuzz_record_crash(
    graph: &dyn EnrichmentGraph,
    engagement: &str,
    log: &str,
    engine: &str,
) -> Result<String, Fail> {
    let Some(engine) = Engine::parse(engine) else {
        return Ok(super::python_json(
            &json!({"error": format!("unknown engine: {engine}")}),
        ));
    };
    let Some(crash) = parse_asan(log)? else {
        return Ok(super::python_json(
            &json!({"error": "no ASan/UBSan signature found in log"}),
        ));
    };
    let vuln_id = record_crash(graph, engagement, &crash, engine)
        .await
        .map_err(graph_fail)?;
    Ok(super::python_json(&json!({
        "vuln_id": vuln_id,
        "severity": crash.severity,
        "sanitizer": crash.sanitizer,
        "kind": crash.kind,
        "file": crash.file,
        "line": json_line(&crash.line),
        "stack_depth": crash.stack.len(),
    })))
}

fn required_str<'a>(
    args: &'a Map<String, Value>,
    name: &str,
    errors: &mut Vec<String>,
) -> Option<&'a str> {
    match args.get(name) {
        Some(Value::String(value)) => Some(value),
        Some(value) => {
            errors.push(format!(
                "{name}\n  Input should be a valid string [type=string_type, input_value={}, input_type={}]",
                super::python_repr(value),
                super::fail_type(value)
            ));
            None
        }
        None => {
            errors.push(format!(
                "{name}\n  Field required [type=missing, input_value={}, input_type=dict]",
                super::python_repr(&Value::Object(args.clone()))
            ));
            None
        }
    }
}

fn parse_args(args: &Map<String, Value>) -> Result<(&str, &str), Fail> {
    let mut errors = Vec::new();
    let log = required_str(args, "log", &mut errors);
    let engine = required_str(args, "engine", &mut errors);
    match (log, engine) {
        (Some(log), Some(engine)) if errors.is_empty() => Ok((log, engine)),
        _ => {
            let noun = if errors.len() == 1 { "error" } else { "errors" };
            Err(Fail::Py(
                "ValidationError",
                format!(
                    "{} validation {noun} for {TOOL}\n{}",
                    errors.len(),
                    errors.join("\n")
                ),
            ))
        }
    }
}

fn tool_with_graph(graph: Arc<dyn EnrichmentGraph>) -> ToolRef {
    tool_fn(
        TOOL,
        DOC,
        json!({
            "type": "object",
            "properties": {
                "log": {"type": "string"},
                "engine": {"type": "string"}
            },
            "required": []
        }),
        move |args, runtime: ToolRuntime| {
            let graph = graph.clone();
            async move {
                let (log, engine) = parse_args(&args)?;
                let engagement = enrichment_engagement(&runtime.state);
                fuzz_record_crash(graph.as_ref(), &engagement, log, engine)
                    .await
                    .map(Value::String)
            }
        },
    )
    .into_ref()
}

/// Unattached production constructor.
pub fn tool() -> ToolRef {
    tool_with_graph(live_enrichment_graph())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use quantum_agent_harness::backends::Fut;
    use quantum_agent_harness::prelude::{
        BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
    };
    use serde_json::json;

    use super::*;
    use crate::research::kg_compat::FakeEnrichmentGraph;
    use crate::roles;
    use crate::{AgentBuild, build_agent};

    const SYMBOLIC_LOG: &str = "=================================================================\n==12345==ERROR: AddressSanitizer: heap-buffer-overflow on address 0x...\nREAD of size 4 at 0x... thread T0\n    #0 0x... in parse_frame src/codec.c:42\n    #1 0x... in main src/main.c:10\nSUMMARY: AddressSanitizer: heap-buffer-overflow src/codec.c:42 in parse_frame\n";
    const HEX_LOG: &str = "==1234==ERROR: AddressSanitizer: heap-buffer-overflow on address 0x602000000010\nREAD of size 4 at 0x602000000010 thread T0\n    #0 0x4f1234 in parse_http /src/parser.c:42:18\n    #1 0x4f5678 in main /src/main.c:10:5\nSUMMARY: AddressSanitizer: heap-buffer-overflow /src/parser.c:42:18 in parse_http";
    const UBSAN_LOG: &str = "/src/foo.c:42:18: runtime error: signed integer overflow: 2147483647 + 1 cannot be represented";

    struct FailingGraph(&'static str);

    impl EnrichmentGraph for FailingGraph {
        fn upsert_node<'a>(
            &'a self,
            _engagement: &'a str,
            _node: &'a EnrichNode,
        ) -> Fut<'a, Result<String, String>> {
            Box::pin(async move { Err(self.0.to_owned()) })
        }

        fn upsert_edge<'a>(
            &'a self,
            _engagement: &'a str,
            _edge: &'a EnrichEdge,
        ) -> Fut<'a, Result<(), String>> {
            Box::pin(async move { Err(self.0.to_owned()) })
        }

        fn stats<'a>(&'a self, _engagement: &'a str) -> Fut<'a, Result<Value, String>> {
            Box::pin(async { Ok(json!({})) })
        }
    }

    fn parse(raw: &str) -> Value {
        serde_json::from_str(raw).expect("crash json")
    }

    fn crash(log: &str) -> Crash {
        parse_asan(log).expect("parse").expect("crash")
    }

    async fn record(graph: &dyn EnrichmentGraph, log: &str, engine: &str) -> String {
        fuzz_record_crash(graph, "legacy", log, engine)
            .await
            .expect("tool json")
    }

    #[test]
    fn symbolic_asan_log_skips_non_hex_frames() {
        let crash = crash(SYMBOLIC_LOG);
        assert_eq!(crash.kind, "heap-buffer-overflow");
        assert_eq!(crash.severity, "critical");
        assert_eq!(crash.file.as_deref(), Some("src/codec.c"));
        assert_eq!(crash.line.as_deref(), Some("42"));
        assert!(crash.stack.is_empty());
    }

    #[test]
    fn hex_asan_log_keeps_two_frames() {
        let crash = crash(HEX_LOG);
        assert_eq!(crash.stack.len(), 2);
        assert_eq!(crash.file.as_deref(), Some("/src/parser.c"));
        assert_eq!(crash.line.as_deref(), Some("42"));
    }

    #[test]
    fn ubsan_log_is_medium_undefined_behaviour() {
        let crash = crash(UBSAN_LOG);
        assert_eq!(crash.sanitizer, "UBSan");
        assert_eq!(crash.kind, "undefined-behaviour");
        assert_eq!(crash.severity, "medium");
        assert_eq!(crash.file.as_deref(), Some("/src/foo.c"));
        assert_eq!(crash.line.as_deref(), Some("42"));
    }

    #[test]
    fn clean_log_has_no_signature() {
        assert!(
            parse_asan("just some normal output")
                .expect("parse")
                .is_none()
        );
        assert!(
            parse_asan("nothing interesting here")
                .expect("parse")
                .is_none()
        );
    }

    #[test]
    fn unknown_kind_defaults_to_high() {
        let crash = crash(
            "==1==ERROR: AddressSanitizer: weird-thing\n    #0 0x123 in foo /src/a.c:1\nSUMMARY: AddressSanitizer: weird-thing /src/a.c:1",
        );
        assert_eq!(crash.severity, "high");
        assert_eq!(crash.stack, vec!["foo /src/a.c:1"]);
    }

    #[test]
    fn stack_keeps_the_first_fifteen_frames() {
        let mut log = String::from("==1==ERROR: AddressSanitizer: double-free\n");
        for index in 0..20 {
            log.push_str(&format!(
                "    #{index} 0x{index:x} in f{index} /src/a.c:{index}\n"
            ));
        }
        log.push_str("SUMMARY: AddressSanitizer: double-free /src/a.c:1\n");
        let crash = crash(&log);
        assert_eq!(crash.stack.len(), 15);
        assert_eq!(crash.stack[0], "f0 /src/a.c:0");
        assert_eq!(crash.stack[14], "f14 /src/a.c:14");
        assert_eq!(crash.severity, "high");
    }

    #[tokio::test]
    async fn recorded_python_dumps_match() {
        let graph = FakeEnrichmentGraph::default();
        assert_eq!(
            record(&graph, SYMBOLIC_LOG, "libfuzzer").await,
            "{\n  \"vuln_id\": \"7c016c8bfdfcd465\",\n  \"severity\": \"critical\",\n  \"sanitizer\": \"ASan\",\n  \"kind\": \"heap-buffer-overflow\",\n  \"file\": \"src/codec.c\",\n  \"line\": 42,\n  \"stack_depth\": 0\n}"
        );
        assert_eq!(
            graph.node_ids(),
            vec!["7c016c8bfdfcd465", "cb78368a74a577b9"]
        );
        assert_eq!(graph.edge_kinds(), vec!["DEFINED_IN"]);

        assert_eq!(
            record(&FakeEnrichmentGraph::default(), UBSAN_LOG, "libfuzzer").await,
            "{\n  \"vuln_id\": \"3a7afe8494b62944\",\n  \"severity\": \"medium\",\n  \"sanitizer\": \"UBSan\",\n  \"kind\": \"undefined-behaviour\",\n  \"file\": \"/src/foo.c\",\n  \"line\": 42,\n  \"stack_depth\": 0\n}"
        );

        let hex = parse(&record(&FakeEnrichmentGraph::default(), HEX_LOG, "afl++").await);
        assert_eq!(hex["vuln_id"], "29298d66cbcd3f06");
        assert_eq!(hex["stack_depth"], 2);
    }

    #[tokio::test]
    async fn leading_zeros_line_zero_and_huge_lines_match_python() {
        let leading = parse(
            &record(
                &FakeEnrichmentGraph::default(),
                "a.py:0042: runtime error: boom",
                "atheris",
            )
            .await,
        );
        assert_eq!(leading["vuln_id"], "092c92a7961b74d3");
        assert_eq!(leading["line"], 42);

        let zero = parse(
            &record(
                &FakeEnrichmentGraph::default(),
                "x/a.rs:0: runtime error: boom\r\nnext",
                "cargo-fuzz",
            )
            .await,
        );
        assert_eq!(zero["vuln_id"], "281eaaf55fd086a8");
        assert_eq!(zero["line"], 0);

        let huge = record(
            &FakeEnrichmentGraph::default(),
            "a.c:99999999999999999999999: runtime error: q",
            "libfuzzer",
        )
        .await;
        assert!(huge.contains("\"vuln_id\": \"ba2980659a83c502\""), "{huge}");
        assert!(huge.contains("\"line\": 99999999999999999999999"), "{huge}");
    }

    #[test]
    fn python_whitespace_and_digits_match_recorded_parser() {
        let vt = crash(
            "AddressSanitizer:\u{000b}heap-buffer-overflow\nSUMMARY: AddressSanitizer: heap-buffer-overflow",
        );
        assert_eq!(vt.kind, "heap-buffer-overflow");
        let ubsan = crash("runtime error:\u{000b}boom x.c:1");
        assert_eq!(ubsan.summary, "boom x.c:1");
        assert_eq!(ubsan.file.as_deref(), Some("x.c"));
        let arabic = crash("a.c:٤٢: runtime error: q");
        assert_eq!(arabic.line.as_deref(), Some("42"));
        let us = crash("AddressSanitizer:\u{001f}heap-use-after-free\nSUMMARY: z");
        assert_eq!(us.kind, "heap-use-after-free");
        let numeric = crash("AddressSanitizer: heap²-overflow\nSUMMARY: x");
        assert_eq!(numeric.kind, "heap²-overflow");
        let combining = crash("AddressSanitizer: heap\u{0301}-overflow\nSUMMARY: x");
        assert_eq!(combining.kind, "heap");
        let stripped = crash(
            "==1==ERROR: AddressSanitizer: heap-buffer-overflow\nSUMMARY: AddressSanitizer: heap-buffer-overflow\u{001f}",
        );
        assert_eq!(
            stripped.summary,
            "SUMMARY: AddressSanitizer: heap-buffer-overflow"
        );
    }

    #[test]
    fn python_int_digit_limit_matches_cpython() {
        let ok = crash(&format!("a.c:{}: runtime error: q", "9".repeat(4300)));
        assert_eq!(ok.line.as_deref().map(str::len), Some(4300));
        match parse_asan(&format!("a.c:{}: runtime error: q", "9".repeat(4301))) {
            Err(Fail::Py(kind, message)) => {
                assert_eq!(kind, "ValueError");
                assert_eq!(
                    message,
                    "Exceeds the limit (4300 digits) for integer string conversion: value has 4301 digits; use sys.set_int_max_str_digits() to increase the limit"
                );
            }
            other => panic!("expected ValueError, got {other:?}"),
        }
        match parse_asan(&format!("a.c:000{}: runtime error: q", "9".repeat(4300))) {
            Err(Fail::Py(kind, message)) => {
                assert_eq!(kind, "ValueError");
                assert!(message.contains("value has 4303 digits"), "{message}");
            }
            other => panic!("expected ValueError, got {other:?}"),
        }
    }

    #[test]
    fn crlf_asan_summary_and_frames_drop_carriage_returns() {
        let crash = crash(&HEX_LOG.replace('\n', "\r\n"));
        assert_eq!(
            crash.summary,
            "SUMMARY: AddressSanitizer: heap-buffer-overflow /src/parser.c:42:18 in parse_http"
        );
        assert_eq!(crash.stack[1], "main /src/main.c:10:5");
    }

    #[tokio::test]
    async fn missing_location_writes_only_the_vulnerability() {
        let graph = FakeEnrichmentGraph::default();
        let dumped = parse(
            &record(
                &graph,
                "==1==ERROR: AddressSanitizer: heap-buffer-overflow\nSUMMARY: AddressSanitizer: heap-buffer-overflow\n",
                "libfuzzer",
            )
            .await,
        );
        assert_eq!(dumped["vuln_id"], "aad4c831410dfe4b");
        assert_eq!(dumped["file"], Value::Null);
        assert_eq!(dumped["line"], Value::Null);
        assert_eq!(graph.node_ids(), vec!["aad4c831410dfe4b"]);
        assert!(graph.edge_kinds().is_empty());
    }

    #[tokio::test]
    async fn error_json_matches_python() {
        let graph = FakeEnrichmentGraph::default();
        assert_eq!(
            record(&graph, "nothing interesting here", "libfuzzer").await,
            "{\n  \"error\": \"no ASan/UBSan signature found in log\"\n}"
        );
        assert_eq!(
            record(&graph, "some log", "badengine").await,
            "{\n  \"error\": \"unknown engine: badengine\"\n}"
        );
        assert_eq!(
            record(&graph, "x", "LIBFUZZER").await,
            "{\n  \"error\": \"unknown engine: LIBFUZZER\"\n}"
        );
        assert!(graph.node_ids().is_empty());
    }

    #[tokio::test]
    async fn missing_graph_config_raises_kgstore_config_error() {
        let error = fuzz_record_crash(
            &FailingGraph(
                "KGStore missing required env vars: DECEPTICON_NEO4J_URI, DECEPTICON_NEO4J_USER, DECEPTICON_NEO4J_PASSWORD",
            ),
            "legacy",
            SYMBOLIC_LOG,
            "libfuzzer",
        )
        .await
        .expect_err("config");
        match error {
            Fail::Py(kind, message) => {
                assert_eq!(kind, "KGStoreConfigError");
                assert!(message.contains("KGStore missing required env vars"));
            }
            other => panic!("expected KGStoreConfigError, got {other:?}"),
        }
    }

    #[test]
    fn validation_errors_match_python_shape() {
        let missing = parse_args(json!({}).as_object().unwrap()).expect_err("missing");
        match missing {
            Fail::Py(kind, message) => {
                assert_eq!(kind, "ValidationError");
                assert_eq!(
                    message,
                    "2 validation errors for fuzz_record_crash\nlog\n  Field required [type=missing, input_value={}, input_type=dict]\nengine\n  Field required [type=missing, input_value={}, input_type=dict]"
                );
            }
            other => panic!("expected ValidationError, got {other:?}"),
        }
        let typed = parse_args(
            json!({"log": 1, "engine": "libfuzzer"})
                .as_object()
                .unwrap(),
        )
        .expect_err("typed");
        match typed {
            Fail::Py(_, message) => {
                assert!(message.contains("log\n  Input should be a valid string"));
            }
            other => panic!("expected ValidationError, got {other:?}"),
        }
    }

    #[test]
    fn tool_name_schema_and_unattached_roles() {
        assert_eq!(tool().name(), TOOL);
        assert_eq!(tool().args_schema()["required"], json!([]));
        let roster: Value =
            serde_json::from_str(include_str!("../../role_roster.json")).expect("roster");
        let names: Vec<_> = roster["specs"]
            .as_array()
            .expect("specs")
            .iter()
            .map(|spec| spec["name"].as_str().expect("role name").to_string())
            .collect();
        assert_eq!(names.len(), 23);
        let backend: BackendRef = Arc::new(StateBackend);
        for role in &names {
            for tools in [
                roles::standard_tools(role, &[], &[], &[], &backend),
                roles::tools_for_role(role, &[], &[], &[], &backend),
            ] {
                let attached: Vec<_> = tools.iter().map(|tool| tool.name().to_string()).collect();
                assert!(
                    !attached.iter().any(|name| name == TOOL),
                    "{role} attached {TOOL}"
                );
            }
        }
    }

    #[tokio::test]
    async fn missing_log_invoke_reaches_python_validation() {
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        TOOL,
                        json!({"engine": "libfuzzer"}),
                        "crash-1",
                    )],
                ),
                json!("Recorded."),
            ])),
            role: "analyst".into(),
            system_prompt: "Record the crash.".into(),
            backend: Arc::new(StateBackend) as BackendRef,
            subagents: vec![],
            tools: vec![tool_with_graph(Arc::new(FakeEnrichmentGraph::default()))],
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .expect("graph");
        match Arc::new(graph)
            .invoke(json!({"messages":[{"role":"user","content":"Record it"}]}))
            .await
        {
            Err(Fail::Py(kind, message)) => {
                assert_eq!(kind, "ValidationError");
                assert!(message.contains("log\n  Field required"), "{message}");
                assert!(!message.contains("Expected a required field"), "{message}");
            }
            other => panic!("expected ValidationError, got {other:?}"),
        }
    }
}
