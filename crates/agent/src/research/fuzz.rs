use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;
use serde_json::{Map, Value, json};

#[path = "fuzz_classify.rs"]
pub mod fuzz_classify;

#[path = "fuzz_record.rs"]
pub mod fuzz_record;

const TOOL: &str = "fuzz_harness";
const DEFAULT_ENTRY: &str = "parse";
const DOC: &str = "Emit a minimal starter harness for a target + engine pair.\n\nENGINES: libfuzzer, afl++, honggfuzz, jazzer, atheris, cargo-fuzz,\ngo-fuzz, boofuzz. Returns ready-to-compile/run source code.\n\nArgs:\n    engine: Fuzzer engine name.\n    target: Module / library under test (used in template strings).\n    entry: Entry function / symbol to attach the harness to.";

const ENGINE_VALUES: [&str; 8] = [
    "libfuzzer",
    "afl++",
    "honggfuzz",
    "jazzer",
    "atheris",
    "cargo-fuzz",
    "go-fuzz",
    "boofuzz",
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Engine {
    Libfuzzer,
    Aflpp,
    Honggfuzz,
    Jazzer,
    Atheris,
    CargoFuzz,
    GoFuzz,
    Boofuzz,
}

impl Engine {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "libfuzzer" => Self::Libfuzzer,
            "afl++" => Self::Aflpp,
            "honggfuzz" => Self::Honggfuzz,
            "jazzer" => Self::Jazzer,
            "atheris" => Self::Atheris,
            "cargo-fuzz" => Self::CargoFuzz,
            "go-fuzz" => Self::GoFuzz,
            "boofuzz" => Self::Boofuzz,
            _ => return None,
        })
    }

    fn value(self) -> &'static str {
        match self {
            Self::Libfuzzer => "libfuzzer",
            Self::Aflpp => "afl++",
            Self::Honggfuzz => "honggfuzz",
            Self::Jazzer => "jazzer",
            Self::Atheris => "atheris",
            Self::CargoFuzz => "cargo-fuzz",
            Self::GoFuzz => "go-fuzz",
            Self::Boofuzz => "boofuzz",
        }
    }
}

const LIBFUZZER_TEMPLATE: &str = r#"// Minimal libFuzzer harness for {target}
// Build: clang -g -fsanitize=fuzzer,address,undefined -o fuzz_{target} fuzz_{target}.c {target}.c
#include <stdint.h>
#include <stddef.h>

extern int {entry}(const uint8_t *data, size_t size);

int LLVMFuzzerTestOneInput(const uint8_t *data, size_t size) {{
    if (size == 0) return 0;
    {entry}(data, size);
    return 0;
}}
"#;

const ATHERIS_TEMPLATE: &str = r#"# Atheris harness for {target}.{entry}
# Run: python fuzz_{target}.py -max_total_time=60 -atheris_runs=10000
import atheris, sys
with atheris.instrument_imports():
    import {target}

def TestOneInput(data: bytes) -> None:
    try:
        {target}.{entry}(data)
    except (ValueError, TypeError):
        return  # expected input validation
    # Any other exception is interesting — let Atheris record a crash

atheris.Setup(sys.argv, TestOneInput)
atheris.Fuzz()
"#;

const JAZZER_TEMPLATE: &str = r#"// Jazzer harness for {target}.{entry}
// Run: jazzer --cp=target.jar --target_class={target}Fuzz --instrumentation_includes={target}.**
import com.code_intelligence.jazzer.api.FuzzedDataProvider;

public class {target}Fuzz {{
    public static void fuzzerTestOneInput(FuzzedDataProvider data) {{
        try {{
            {target}.{entry}(data.consumeRemainingAsBytes());
        }} catch (IllegalArgumentException ignored) {{
        }}
    }}
}}
"#;

const CARGO_FUZZ_TEMPLATE: &str = r#"// cargo-fuzz harness for {target}::{entry}
// Create with: cargo fuzz init && cargo fuzz add {entry}
// Run with:    cargo fuzz run {entry} -- -max_total_time=60
#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {{
    let _ = {target}::{entry}(data);
}});
"#;

const GO_FUZZ_TEMPLATE: &str = r#"// Go 1.18+ native fuzzing harness for {target}.{entry}
// Run: go test -fuzz=Fuzz{entry} -fuzztime=60s
package {target}

import "testing"

func Fuzz{entry}(f *testing.F) {{
    f.Add([]byte("seed"))
    f.Fuzz(func(t *testing.T, data []byte) {{
        _, _ = {entry}(data)
    }})
}}
"#;

const BOOFUZZ_TEMPLATE: &str = r#"# boofuzz harness for {target} ({entry} protocol)
# Run: python fuzz_{target}.py
from boofuzz import *

session = Session(target=Target(connection=SocketConnection("TARGET_IP", 9999, proto="tcp")))

s_initialize("{entry}_packet")
s_string("USER", fuzzable=True)
s_delim(" ")
s_string("GUEST", fuzzable=True)
s_static("\r\n")

session.connect(s_get("{entry}_packet"))
session.fuzz()
"#;

fn template_for(engine: Engine) -> Option<&'static str> {
    Some(match engine {
        Engine::Libfuzzer | Engine::Aflpp | Engine::Honggfuzz => LIBFUZZER_TEMPLATE,
        Engine::Atheris => ATHERIS_TEMPLATE,
        Engine::Jazzer => JAZZER_TEMPLATE,
        Engine::CargoFuzz => CARGO_FUZZ_TEMPLATE,
        Engine::GoFuzz => GO_FUZZ_TEMPLATE,
        Engine::Boofuzz => BOOFUZZ_TEMPLATE,
    })
}

fn fill(template: &str, target: &str, entry: &str) -> String {
    let mut out = String::with_capacity(template.len() + target.len() + entry.len());
    let mut rest = template;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("{{") {
            out.push('{');
            rest = after;
        } else if let Some(after) = rest.strip_prefix("}}") {
            out.push('}');
            rest = after;
        } else if let Some(after) = rest.strip_prefix("{target}") {
            out.push_str(target);
            rest = after;
        } else if let Some(after) = rest.strip_prefix("{entry}") {
            out.push_str(entry);
            rest = after;
        } else {
            let ch = rest.chars().next().expect("non-empty template");
            out.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
    }
    out
}

fn python_json(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}

pub fn harness_for(engine: Engine, target: &str, entry: &str) -> String {
    match template_for(engine) {
        Some(template) => fill(template, target, entry),
        None => String::new(),
    }
}

pub fn fuzz_harness(engine: &str, target: &str, entry: &str) -> String {
    let Some(parsed) = Engine::parse(engine) else {
        return python_json(&json!({
            "error": format!("unknown engine: {engine}"),
            "valid": ENGINE_VALUES,
        }));
    };
    match template_for(parsed) {
        Some(_) => python_json(&json!({
            "engine": parsed.value(),
            "source": harness_for(parsed, target, entry),
        })),
        None => python_json(&json!({
            "error": format!("no harness template for engine {}", parsed.value()),
        })),
    }
}

fn required_str<'a>(
    args: &'a Map<String, Value>,
    name: &str,
    errors: &mut Vec<String>,
) -> Option<&'a str> {
    match args.get(name) {
        Some(Value::String(value)) => Some(value),
        Some(value) => {
            errors.push(string_type_error(name, value));
            None
        }
        None => {
            errors.push(missing_error(name, args));
            None
        }
    }
}

fn optional_str<'a>(
    args: &'a Map<String, Value>,
    name: &str,
    default: &'a str,
    errors: &mut Vec<String>,
) -> Option<&'a str> {
    match args.get(name) {
        None => Some(default),
        Some(Value::String(value)) => Some(value),
        Some(value) => {
            errors.push(string_type_error(name, value));
            None
        }
    }
}

fn missing_error(name: &str, args: &Map<String, Value>) -> String {
    format!(
        "{name}\n  Field required [type=missing, input_value={}, input_type=dict]",
        python_repr(&Value::Object(args.clone()))
    )
}

fn string_type_error(name: &str, value: &Value) -> String {
    format!(
        "{name}\n  Input should be a valid string [type=string_type, input_value={}, input_type={}]",
        python_repr(value),
        fail_type(value)
    )
}

fn python_repr(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => python_repr_str(text),
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(python_repr).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(key, item)| format!("{}: {}", python_repr_str(key), python_repr(item)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn python_repr_str(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(quote);
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

fn fail_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) if number.as_i64().is_some() || number.as_u64().is_some() => "int",
        Value::Number(_) => "float",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

fn validation_error(errors: &[String]) -> Fail {
    let noun = if errors.len() == 1 { "error" } else { "errors" };
    Fail::Py(
        "ValidationError",
        format!(
            "{} validation {noun} for {TOOL}\n{}",
            errors.len(),
            errors.join("\n")
        ),
    )
}

fn call(args: &Map<String, Value>) -> Result<String, Fail> {
    let mut errors = Vec::new();
    let engine = required_str(args, "engine", &mut errors);
    let target = required_str(args, "target", &mut errors);
    let entry = optional_str(args, "entry", DEFAULT_ENTRY, &mut errors);
    match (engine, target, entry) {
        (Some(engine), Some(target), Some(entry)) if errors.is_empty() => {
            Ok(fuzz_harness(engine, target, entry))
        }
        _ => Err(validation_error(&errors)),
    }
}

pub fn tool() -> ToolRef {
    tool_fn(
        TOOL,
        DOC,
        json!({
            "type": "object",
            "properties": {
                "engine": {"type": "string"},
                "target": {"type": "string"},
                "entry": {"type": "string", "default": "parse"}
            },
            "required": ["engine", "target"]
        }),
        |args, _runtime: ToolRuntime| async move { call(&args).map(Value::String) },
    )
    .into_ref()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use quantum_agent_harness::prelude::{
        BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
    };
    use serde_json::json;
    use sha2::{Digest, Sha256};

    use super::*;
    use crate::roles;
    use crate::{AgentBuild, build_agent};

    const FIXTURE_TARGET: &str = "parser";
    const FIXTURE_ENTRY: &str = "parse_http";

    fn parse(raw: &str) -> Value {
        serde_json::from_str(raw).expect("fuzz json")
    }

    fn tool_json(text: &str) -> Value {
        let trimmed = text.trim();
        if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
            return value;
        }
        let start = trimmed.find('{').expect("fuzz tool json");
        let end = trimmed.rfind('}').expect("fuzz tool json");
        serde_json::from_str(&trimmed[start..=end]).expect("fuzz tool json")
    }

    fn source_of(engine: &str) -> String {
        parse(&fuzz_harness(engine, FIXTURE_TARGET, FIXTURE_ENTRY))["source"]
            .as_str()
            .expect("source")
            .to_string()
    }

    fn sha256_hex(text: &str) -> String {
        Sha256::digest(text.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    fn expect_validation(result: Result<String, Fail>, needle: &str) {
        match result {
            Err(Fail::Py(kind, message)) => {
                assert_eq!(kind, "ValidationError");
                assert!(message.contains(needle), "{message}");
            }
            other => panic!("expected ValidationError, got {other:?}"),
        }
    }

    fn expect_validation_body(result: Result<String, Fail>, body: &str) {
        match result {
            Err(Fail::Py(kind, message)) => {
                assert_eq!(kind, "ValidationError");
                assert_eq!(message, body);
            }
            other => panic!("expected ValidationError, got {other:?}"),
        }
    }

    async fn invoke_tool(args: Value) -> Result<String, Fail> {
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai("", None, &[messages::ToolCall::new(TOOL, args, "fuzz-1")]),
                json!("Recorded."),
            ])),
            role: "analyst".into(),
            system_prompt: "Read the harness as data.".into(),
            backend: Arc::new(StateBackend) as BackendRef,
            subagents: vec![],
            tools: vec![tool()],
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .expect("graph");
        let state = json!({"messages":[{"role":"user","content":"Emit a harness"}]});
        match Arc::new(graph).invoke(state).await {
            Ok(output) => {
                let message = output.value["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|message| {
                        message.get("tool_call_id").and_then(Value::as_str) == Some("fuzz-1")
                    })
                    .unwrap();
                Ok(messages::content_text(message))
            }
            Err(error) => Err(error),
        }
    }

    #[test]
    fn fixture_hashes_match_python_sources() {
        let cases = [
            (
                "libfuzzer",
                "bc8ce7223be3d85281d9c683ca7e700491a7fa3fab75a9aa56589a03f727e435",
                368,
            ),
            (
                "afl++",
                "bc8ce7223be3d85281d9c683ca7e700491a7fa3fab75a9aa56589a03f727e435",
                368,
            ),
            (
                "honggfuzz",
                "bc8ce7223be3d85281d9c683ca7e700491a7fa3fab75a9aa56589a03f727e435",
                368,
            ),
            (
                "jazzer",
                "987aad3b540a94cd7e47d1a8ea82fdc7cf166dae283c13ed1da6eb145d470e2e",
                438,
            ),
            (
                "atheris",
                "387e5faaee9e0e2ae18799e6cffaee35fa3c92ece54626ea632fd2ef9badb5c4",
                466,
            ),
            (
                "cargo-fuzz",
                "ad85acf3efe10d69763220a63583f267c13150f0c3f8611feebaad6735138542",
                286,
            ),
            (
                "go-fuzz",
                "88a5b9fa88bfa48f5690d55c47b81ed0865d504c2c7ca44969646d06e3d16087",
                290,
            ),
            (
                "boofuzz",
                "898f6edfbfc32f5dc3e23a350b5edbcf902b8791e937a914f03799aad731cfb6",
                387,
            ),
        ];
        for (engine, digest, length) in cases {
            let source = source_of(engine);
            assert!(source.ends_with('\n'), "{engine}");
            assert_eq!(source.chars().count(), length, "{engine}");
            assert_eq!(sha256_hex(&source), digest, "{engine}");
            let dumped = parse(&fuzz_harness(engine, FIXTURE_TARGET, FIXTURE_ENTRY));
            assert_eq!(dumped["engine"], engine);
        }
    }

    #[test]
    fn afl_and_honggfuzz_reuse_libfuzzer_source() {
        let libfuzzer = source_of("libfuzzer");
        assert_eq!(source_of("afl++"), libfuzzer);
        assert_eq!(source_of("honggfuzz"), libfuzzer);
        assert_eq!(
            parse(&fuzz_harness("afl++", FIXTURE_TARGET, FIXTURE_ENTRY))["engine"],
            "afl++"
        );
        assert_eq!(
            parse(&fuzz_harness("honggfuzz", FIXTURE_TARGET, FIXTURE_ENTRY))["engine"],
            "honggfuzz"
        );
    }

    #[test]
    fn omitted_entry_equals_parse() {
        let omitted = call(
            &json!({"engine": "libfuzzer", "target": "libpng"})
                .as_object()
                .unwrap()
                .clone(),
        )
        .expect("omitted entry");
        let explicit = fuzz_harness("libfuzzer", "libpng", "parse");
        assert_eq!(omitted, explicit);
        assert_eq!(
            harness_for(Engine::Libfuzzer, "libpng", DEFAULT_ENTRY),
            parse(&explicit)["source"].as_str().unwrap()
        );
    }

    #[test]
    fn unknown_engine_json_keeps_valid_order() {
        let expected = "{\n  \"error\": \"unknown engine: notanengine\",\n  \"valid\": [\n    \"libfuzzer\",\n    \"afl++\",\n    \"honggfuzz\",\n    \"jazzer\",\n    \"atheris\",\n    \"cargo-fuzz\",\n    \"go-fuzz\",\n    \"boofuzz\"\n  ]\n}";
        assert_eq!(fuzz_harness("notanengine", "foo", "bar"), expected);
        for engine in ["LIBFUZZER", "", "afl", " libfuzzer"] {
            let dumped = fuzz_harness(engine, "foo", "bar");
            let value = parse(&dumped);
            assert_eq!(value["error"], format!("unknown engine: {engine}"));
            assert_eq!(value["valid"], json!(ENGINE_VALUES));
            assert!(!dumped.ends_with('\n'));
        }
        assert!(fuzz_harness("", "foo", "bar").contains("unknown engine: "));
    }

    #[test]
    fn brace_unicode_empty_target_and_empty_entry_fills() {
        for (target, entry) in [
            ("foo{bar}", "parse"),
            ("foo{", "parse"),
            ("parser", "parse{x}"),
            ("foo{{bar}}", "parse"),
        ] {
            let source = parse(&fuzz_harness("libfuzzer", target, entry))["source"]
                .as_str()
                .unwrap()
                .to_string();
            assert!(source.contains(target), "{target}");
            assert!(source.contains(entry), "{entry}");
        }
        let unicode = fuzz_harness("libfuzzer", "파서", "parse");
        assert!(unicode.contains("파서"));
        assert!(!unicode.contains("\\u"));
        let empty_target = parse(&fuzz_harness("libfuzzer", "", "parse"))["source"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(empty_target.starts_with("// Minimal libFuzzer harness for \n"));
        assert!(empty_target.contains("fuzz_.c"));
        assert!(empty_target.contains("fuzz_.c .c"));
        let empty_entry = parse(&fuzz_harness("libfuzzer", "parser", ""))["source"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(empty_entry.contains("extern int (const uint8_t *data, size_t size);"));
        let quoted = fuzz_harness("libfuzzer", "foo\"bar", "parse");
        assert!(quoted.contains("foo\\\"bar"));
        assert!(
            parse(&quoted)["source"]
                .as_str()
                .unwrap()
                .contains("foo\"bar")
        );
        let go = source_of("go-fuzz");
        assert!(go.contains("Fuzzparse_http"));
        let boofuzz = source_of("boofuzz");
        assert!(boofuzz.contains("s_static(\"\\r\\n\")"));
        assert!(!boofuzz.contains("s_static(\"\r\n\")"));
    }

    #[test]
    fn json_dump_keeps_key_order_indent_and_unicode() {
        let dumped = fuzz_harness("libfuzzer", "파서", "parse");
        assert!(dumped.starts_with("{\n  \"engine\": \"libfuzzer\",\n  \"source\": \""));
        assert!(dumped.contains("파서"));
        assert!(!dumped.ends_with('\n'));
        let keys: Vec<_> = parse(&dumped)
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(keys, ["engine", "source"]);
        let unknown = fuzz_harness("notanengine", "foo", "bar");
        let unknown_keys: Vec<_> = parse(&unknown)
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(unknown_keys, ["error", "valid"]);
        assert!(unknown.starts_with("{\n  \"error\":"));
        assert!(!unknown.ends_with('\n'));
    }

    #[test]
    fn missing_template_returns_error_json_only() {
        let dumped = python_json(&json!({
            "error": "no harness template for engine libfuzzer",
        }));
        assert_eq!(
            dumped,
            "{\n  \"error\": \"no harness template for engine libfuzzer\"\n}"
        );
        assert_eq!(parse(&dumped).as_object().unwrap().len(), 1);
    }

    #[test]
    fn wrapper_raises_validation_errors() {
        expect_validation(
            call(json!({"target": "x"}).as_object().unwrap()),
            "engine\n  Field required",
        );
        expect_validation(
            call(json!({"engine": "libfuzzer"}).as_object().unwrap()),
            "target\n  Field required",
        );
        expect_validation(
            call(json!({"engine": null, "target": "x"}).as_object().unwrap()),
            "engine\n  Input should be a valid string",
        );
        expect_validation(
            call(
                json!({"engine": "libfuzzer", "target": null})
                    .as_object()
                    .unwrap(),
            ),
            "target\n  Input should be a valid string",
        );
        expect_validation(
            call(
                json!({"engine": "libfuzzer", "target": "x", "entry": null})
                    .as_object()
                    .unwrap(),
            ),
            "entry\n  Input should be a valid string",
        );
        expect_validation(
            call(json!({"engine": 1, "target": "x"}).as_object().unwrap()),
            "engine\n  Input should be a valid string",
        );
        expect_validation(
            call(json!({"engine": true, "target": "x"}).as_object().unwrap()),
            "engine\n  Input should be a valid string",
        );
        expect_validation(
            call(json!({"engine": [], "target": "x"}).as_object().unwrap()),
            "engine\n  Input should be a valid string",
        );
        expect_validation(
            call(
                json!({"engine": "libfuzzer", "target": 1})
                    .as_object()
                    .unwrap(),
            ),
            "target\n  Input should be a valid string",
        );
        expect_validation(
            call(
                json!({"engine": "libfuzzer", "target": "x", "entry": 1})
                    .as_object()
                    .unwrap(),
            ),
            "entry\n  Input should be a valid string",
        );
        let extra = call(
            json!({"engine": "libfuzzer", "target": "parser", "entry": "parse_http", "nope": 1})
                .as_object()
                .unwrap(),
        )
        .expect("extra arg");
        assert_eq!(parse(&extra)["engine"], "libfuzzer");
        expect_validation_body(
            call(json!({}).as_object().unwrap()),
            "2 validation errors for fuzz_harness\nengine\n  Field required [type=missing, input_value={}, input_type=dict]\ntarget\n  Field required [type=missing, input_value={}, input_type=dict]",
        );
        expect_validation_body(
            call(json!({"engine": 1, "target": 1}).as_object().unwrap()),
            "2 validation errors for fuzz_harness\nengine\n  Input should be a valid string [type=string_type, input_value=1, input_type=int]\ntarget\n  Input should be a valid string [type=string_type, input_value=1, input_type=int]",
        );
        expect_validation_body(
            call(
                json!({"engine": "libfuzzer", "target": 1, "entry": 2})
                    .as_object()
                    .unwrap(),
            ),
            "2 validation errors for fuzz_harness\ntarget\n  Input should be a valid string [type=string_type, input_value=1, input_type=int]\nentry\n  Input should be a valid string [type=string_type, input_value=2, input_type=int]",
        );
        expect_validation_body(
            call(
                json!({"engine": {"a": 1}, "target": "x"})
                    .as_object()
                    .unwrap(),
            ),
            "1 validation error for fuzz_harness\nengine\n  Input should be a valid string [type=string_type, input_value={'a': 1}, input_type=dict]",
        );
        expect_validation_body(
            call(
                json!({"engine": "libfuzzer", "target": ["x"]})
                    .as_object()
                    .unwrap(),
            ),
            "1 validation error for fuzz_harness\ntarget\n  Input should be a valid string [type=string_type, input_value=['x'], input_type=list]",
        );
        expect_validation_body(
            call(
                json!({"engine": [1, "a"], "target": "x"})
                    .as_object()
                    .unwrap(),
            ),
            "1 validation error for fuzz_harness\nengine\n  Input should be a valid string [type=string_type, input_value=[1, 'a'], input_type=list]",
        );
        expect_validation_body(
            call(
                json!({"engine": [108, 105], "target": "x"})
                    .as_object()
                    .unwrap(),
            ),
            "1 validation error for fuzz_harness\nengine\n  Input should be a valid string [type=string_type, input_value=[108, 105], input_type=list]",
        );
    }

    #[test]
    fn tool_name_is_fuzz_harness() {
        assert_eq!(tool().name(), "fuzz_harness");
        assert_eq!(
            tool().args_schema()["required"],
            json!(["engine", "target"])
        );
        assert_eq!(
            tool().args_schema()["properties"]["entry"]["default"],
            "parse"
        );
    }

    #[test]
    fn tools_stay_unattached_on_live_roles() {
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
    async fn tool_ref_matches_python_success_and_raise_paths() {
        let raw = invoke_tool(json!({
            "engine": "libfuzzer",
            "target": "parser",
            "entry": "parse_http"
        }))
        .await
        .expect("success");
        assert_eq!(
            sha256_hex(tool_json(&raw)["source"].as_str().unwrap()),
            "bc8ce7223be3d85281d9c683ca7e700491a7fa3fab75a9aa56589a03f727e435"
        );
        let missing = invoke_tool(json!({"target": "x"}))
            .await
            .expect("missing engine stays a tool error");
        assert!(
            missing.contains("Error invoking tool 'fuzz_harness'")
                && missing.contains("engine")
                && missing.to_lowercase().contains("required"),
            "{missing}"
        );
        let typed = invoke_tool(json!({"engine": 1, "target": "x"}))
            .await
            .expect("non-string engine stays a tool error");
        assert!(
            typed.contains("Error invoking tool 'fuzz_harness'")
                && typed.contains("engine")
                && typed.to_lowercase().contains("string"),
            "{typed}"
        );
        let unknown = invoke_tool(json!({"engine": "LIBFUZZER", "target": "parser"}))
            .await
            .expect("unknown engine json");
        assert_eq!(tool_json(&unknown)["error"], "unknown engine: LIBFUZZER");
    }
}
