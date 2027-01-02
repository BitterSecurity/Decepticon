use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use serde_json::{Map, Value, json};

const TOOL_NAME: &str = "github_dork_target";
const TOOL_DOC: &str = "Generate GitHub search queries for target-specific leaked secrets.\n\nReturns structured queries the agent can paste into GitHub code search\nor feed to ``web_search``.\n\nArgs:\n    target: Domain or company name (e.g. ``\"example.com\"``).\n    org_name: GitHub organisation handle (optional).";

struct QueryTemplate {
    query: &'static str,
    description: &'static str,
    search_url: &'static str,
}

const TARGET_QUERIES: &[QueryTemplate] = &[
    QueryTemplate {
        query: "\"{target}\" password OR secret OR api_key",
        description: "Credentials and API keys mentioning target",
        search_url: "https://github.com/search?q=%22{target}%22+password+OR+secret+OR+api_key&type=code",
    },
    QueryTemplate {
        query: "\"{target}\" filename:.env",
        description: "Leaked .env files referencing target",
        search_url: "https://github.com/search?q=%22{target}%22+filename%3A.env&type=code",
    },
    QueryTemplate {
        query: "\"{target}\" filename:docker-compose",
        description: "Docker Compose files with target infrastructure",
        search_url: "https://github.com/search?q=%22{target}%22+filename%3Adocker-compose&type=code",
    },
    QueryTemplate {
        query: "\"{target}\" filename:terraform",
        description: "Terraform configs exposing target cloud infra",
        search_url: "https://github.com/search?q=%22{target}%22+filename%3Aterraform&type=code",
    },
    QueryTemplate {
        query: "\"{target}\" AWS_SECRET_ACCESS_KEY OR PRIVATE_KEY",
        description: "AWS secrets or private keys mentioning target",
        search_url: "https://github.com/search?q=%22{target}%22+AWS_SECRET_ACCESS_KEY+OR+PRIVATE_KEY&type=code",
    },
];

fn strip_wildcard(target: &str) -> String {
    target
        .strip_prefix("*.")
        .unwrap_or(target)
        .trim()
        .to_lowercase()
}

fn query_record(query: String, description: String, search_url: String) -> Value {
    let mut record = Map::new();
    record.insert("query".into(), Value::String(query));
    record.insert("description".into(), Value::String(description));
    record.insert("search_url".into(), Value::String(search_url));
    Value::Object(record)
}

fn fill_target(template: &str, target: &str) -> String {
    template.replace("{target}", target)
}

fn dump_result(target: &str, queries: Vec<Value>) -> String {
    let mut root = Map::new();
    root.insert("target".into(), Value::String(target.to_owned()));
    root.insert("queries".into(), Value::Array(queries));
    serde_json::to_string_pretty(&Value::Object(root)).expect("github dork json")
}

pub fn github_dork_target(target: &str, org_name: &str) -> String {
    let target = strip_wildcard(target);
    let mut queries: Vec<Value> = TARGET_QUERIES
        .iter()
        .map(|template| {
            query_record(
                fill_target(template.query, &target),
                template.description.to_owned(),
                fill_target(template.search_url, &target),
            )
        })
        .collect();
    if !org_name.is_empty() {
        queries.insert(
            1,
            query_record(
                format!("org:{org_name} password OR token"),
                format!("Credentials in {org_name}'s public repositories"),
                format!("https://github.com/search?q=org%3A{org_name}+password+OR+token&type=code"),
            ),
        );
    }
    dump_result(&target, queries)
}

fn required_str<'a>(args: &'a Map<String, Value>, name: &str) -> Result<&'a str, Fail> {
    match args.get(name) {
        Some(Value::String(value)) => Ok(value),
        Some(value) => Err(string_type_error(name, value)),
        None => Err(missing_error(name, args)),
    }
}

fn optional_str<'a>(
    args: &'a Map<String, Value>,
    name: &str,
    default: &'a str,
) -> Result<&'a str, Fail> {
    match args.get(name) {
        None => Ok(default),
        Some(Value::String(value)) => Ok(value),
        Some(value) => Err(string_type_error(name, value)),
    }
}

fn missing_error(name: &str, args: &Map<String, Value>) -> Fail {
    Fail::Py(
        "ValidationError",
        format!(
            "1 validation error for {TOOL_NAME}\n{name}\n  Field required [type=missing, input_value={}, input_type=dict]",
            pydantic_dict(args)
        ),
    )
}

fn string_type_error(name: &str, value: &Value) -> Fail {
    Fail::Py(
        "ValidationError",
        format!(
            "1 validation error for {TOOL_NAME}\n{name}\n  Input should be a valid string [type=string_type, input_value={}, input_type={}]",
            fail_input(value),
            fail_type(value)
        ),
    )
}

fn pydantic_dict(args: &Map<String, Value>) -> String {
    if args.is_empty() {
        return "{}".into();
    }
    let parts: Vec<_> = args
        .iter()
        .map(|(key, value)| format!("'{key}': {}", fail_input(value)))
        .collect();
    format!("{{{}}}", parts.join(", "))
}

fn fail_input(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => format!("'{text}'"),
        other => other.to_string(),
    }
}

fn fail_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) if number.is_i64() || number.is_u64() => "int",
        Value::Number(_) => "float",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

fn invoke(args: &Map<String, Value>) -> Result<String, Fail> {
    let target = required_str(args, "target")?;
    let org_name = optional_str(args, "org_name", "")?;
    Ok(github_dork_target(target, org_name))
}

pub fn tool() -> ToolRef {
    tool_fn(
        TOOL_NAME,
        TOOL_DOC,
        json!({
            "type": "object",
            "properties": {
                "target": {"type": "string"},
                "org_name": {"type": "string", "default": ""}
            },
            "required": ["target"]
        }),
        |args, _runtime| async move { invoke(&args).map(Value::String) },
    )
    .into_ref()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use quantum_agent_harness::prelude::{
        BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
    };
    use sha2::{Digest, Sha256};

    use super::*;
    use crate::roles;
    use crate::{AgentBuild, build_agent};

    fn sha256_hex(text: &str) -> String {
        format!("{:x}", Sha256::digest(text.as_bytes()))
    }

    fn assert_dump(target: &str, org_name: &str, expected: &str) {
        let dump = github_dork_target(target, org_name);
        assert_eq!(sha256_hex(&dump), expected, "{dump}");
        assert!(!dump.ends_with('\n'));
    }

    fn expect_validation(args: Value, field: &str) {
        match invoke(args.as_object().unwrap()) {
            Err(Fail::Py(kind, message)) => {
                assert_eq!(kind, "ValidationError");
                assert!(message.contains(field), "{message}");
                assert!(message.contains("validation error for github_dork_target"));
            }
            other => panic!("expected ValidationError, got {other:?}"),
        }
    }

    async fn invoke_tool_path(args: Value) -> String {
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(TOOL_NAME, args, "github-dork-1")],
                ),
                json!("Done."),
            ])),
            role: "analyst".into(),
            system_prompt: "Generate GitHub dork queries.".into(),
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
        .unwrap();
        let state = Arc::new(graph)
            .invoke(json!({"messages":[{"role":"user","content":"Generate GitHub dorks"}]}))
            .await
            .unwrap()
            .value;
        let reply = state["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| {
                message.get("tool_call_id").and_then(Value::as_str) == Some("github-dork-1")
            })
            .unwrap();
        let text = messages::content_text(reply);
        text.strip_prefix("<untrusted_tool_output>\n")
            .and_then(|value| value.strip_suffix("\n</untrusted_tool_output>"))
            .unwrap_or(&text)
            .to_owned()
    }

    #[test]
    fn fixture_hashes_match_python_oracle() {
        const DEFAULT: &str = "cd6675243d7aa6b4b3062af7baeeddc6cd9f82d149eecdb46e46c2a9262c9f60";
        const ORG_ACME: &str = "a6316bf9406f715738a2e45e4900a4e4319313deaf3e4d217dc928d403200b2c";
        const EMPTY_TARGET: &str =
            "5a4843545463364a9cf6f2dee54a48033f5d23fb5c637c14b5ee982d79c367a0";
        assert_dump("example.com", "", DEFAULT);
        assert_dump("*.Example.COM", "", DEFAULT);
        assert_dump("  Example.COM  ", "", DEFAULT);
        assert_dump("\texample.com\n", "", DEFAULT);
        assert_dump("example.com", "acme", ORG_ACME);
        assert_dump("*.Example.COM", "acme", ORG_ACME);
        assert_dump(
            "example.com",
            "ACME",
            "45a156b3a08ed7ba6a64af6242231d9ec7feb4d2c37433ca3bf5880db4051ed2",
        );
        assert_dump(
            "example.com",
            "   ",
            "c67eb4abde696cbdda5348828934237537400e784d205be718ce0b2d594271ad",
        );
        assert_dump(
            "예시.한국",
            "",
            "b8a744a6754bf8a0dbf63c03d7176eef46691bf5ab5773790e24de41da3feb56",
        );
        assert_dump("", "", EMPTY_TARGET);
        assert_dump("   ", "", EMPTY_TARGET);
        assert_dump("*.", "", EMPTY_TARGET);
        assert_dump(
            "*",
            "",
            "2efa147a4139df4ba80d4dce14c10359f30b9bbdbc4989c3c6cc128b22689233",
        );
        assert_dump(
            "*.*.example.com",
            "",
            "62991efe4efe8f61a5b95580d194872c1ecccd4a57dbeaccb8a952a34308a15e",
        );
        assert_dump(
            "ex ample.com",
            "",
            "e3045377cd52a62f7dc198782083e0f142d7ac60106c72a25167182d8e30642e",
        );
        assert_dump(
            "*.foo.bar",
            "",
            "777e1c071e528a219b9c19a5659240984c1f712474b828abbe4b17d473c71726",
        );
        assert_dump(
            "example.com",
            "acme/evil",
            "0766e5597768fbe94ca16b24b52a005f59949f177e36ee5f3e63091cd2f283da",
        );
        assert_dump(
            "ex\"ample.com",
            "",
            "f9e2774a000135bd5aea37b1c097457a21147760389838e919fbbcf3de228b14",
        );
        let hangul = github_dork_target("예시.한국", "");
        assert_eq!(hangul.len(), 1289);
        assert!(hangul.contains("예시.한국"));
        assert!(!hangul.contains("\\u"));
    }

    #[test]
    fn omitted_org_and_invoke_defaults() {
        let omitted = invoke(json!({"target": "example.com"}).as_object().unwrap()).unwrap();
        assert_eq!(
            sha256_hex(&omitted),
            "cd6675243d7aa6b4b3062af7baeeddc6cd9f82d149eecdb46e46c2a9262c9f60"
        );
        let empty_org = invoke(
            json!({"target": "example.com", "org_name": ""})
                .as_object()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(omitted, empty_org);
        let extra = invoke(
            json!({"target": "example.com", "nope": 1})
                .as_object()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(omitted, extra);
        let parsed: Value = serde_json::from_str(&omitted).unwrap();
        let keys: Vec<_> = parsed.as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys, ["target", "queries"]);
        let first = parsed["queries"][0].as_object().unwrap();
        let query_keys: Vec<_> = first.keys().cloned().collect();
        assert_eq!(query_keys, ["query", "description", "search_url"]);
        assert!(omitted.starts_with("{\n  \"target\": \"example.com\""));
        let org = invoke(
            json!({"target": "example.com", "org_name": "acme"})
                .as_object()
                .unwrap(),
        )
        .unwrap();
        let org_parsed: Value = serde_json::from_str(&org).unwrap();
        assert_eq!(org_parsed["queries"].as_array().unwrap().len(), 6);
        assert_eq!(
            org_parsed["queries"][1]["query"],
            "org:acme password OR token"
        );
        let quote = github_dork_target("ex\"ample.com", "");
        let parsed_quote: Value = serde_json::from_str(&quote).unwrap();
        assert_eq!(parsed_quote["target"], "ex\"ample.com");
        assert!(
            parsed_quote["queries"][0]["search_url"]
                .as_str()
                .unwrap()
                .contains("ex\"ample.com")
        );
    }

    #[test]
    fn tool_name_and_lookup_stay_unchanged() {
        assert_eq!(tool().name(), "github_dork_target");
        assert_eq!(crate::research::lookup::tool().name(), "cve_lookup");
    }

    #[test]
    fn raise_paths_keep_validation_error() {
        expect_validation(json!({}), "target");
        expect_validation(json!({"target": null}), "target");
        expect_validation(json!({"target": 1}), "target");
        expect_validation(json!({"target": true}), "target");
        expect_validation(json!({"target": false}), "target");
        expect_validation(json!({"target": 1.5}), "target");
        expect_validation(json!({"target": ["example.com"]}), "target");
        expect_validation(json!({"target": {"d": "example.com"}}), "target");
        expect_validation(
            json!({"target": "example.com", "org_name": null}),
            "org_name",
        );
        expect_validation(json!({"target": "example.com", "org_name": 1}), "org_name");
        expect_validation(
            json!({"target": "example.com", "org_name": true}),
            "org_name",
        );
        expect_validation(
            json!({"target": "example.com", "org_name": false}),
            "org_name",
        );
        expect_validation(
            json!({"target": "example.com", "org_name": ["acme"]}),
            "org_name",
        );
        expect_validation(
            json!({"target": "example.com", "org_name": {"a": 1}}),
            "org_name",
        );
        match invoke(json!({}).as_object().unwrap()) {
            Err(Fail::Py(_, message)) => {
                assert!(
                    message
                        .contains("Field required [type=missing, input_value={}, input_type=dict]")
                );
            }
            other => panic!("expected missing target, got {other:?}"),
        }
        match invoke(json!({"target": null}).as_object().unwrap()) {
            Err(Fail::Py(_, message)) => {
                assert!(message.contains(
                    "Input should be a valid string [type=string_type, input_value=None, input_type=NoneType]"
                ));
            }
            other => panic!("expected string type, got {other:?}"),
        }
        match invoke(
            json!({"target": "example.com", "org_name": null})
                .as_object()
                .unwrap(),
        ) {
            Err(Fail::Py(_, message)) => {
                assert!(message.contains(
                    "Input should be a valid string [type=string_type, input_value=None, input_type=NoneType]"
                ));
            }
            other => panic!("expected org string type, got {other:?}"),
        }
    }

    #[test]
    fn github_dork_target_stays_off_live_role_inventories() {
        let backend: BackendRef = Arc::new(StateBackend);
        let roster = roles::builtin_roster();
        assert_eq!(roster.specs.len(), 23);
        for spec in roster.specs {
            let standard: Vec<_> = roles::standard_tools(&spec.name, &[], &[], &[], &backend)
                .iter()
                .map(|attached| attached.name().to_string())
                .collect();
            let selected: Vec<_> = roles::tools_for_role(&spec.name, &[], &[], &[], &backend)
                .iter()
                .map(|attached| attached.name().to_string())
                .collect();
            assert!(
                !standard.iter().any(|name| name == TOOL_NAME),
                "{} standard_tools attached {TOOL_NAME}",
                spec.name
            );
            assert!(
                !selected.iter().any(|name| name == TOOL_NAME),
                "{} tools_for_role attached {TOOL_NAME}",
                spec.name
            );
        }
    }

    #[tokio::test]
    async fn tool_call_path_matches_python_default_and_org() {
        let default = invoke_tool_path(json!({"target": "example.com"})).await;
        assert_eq!(
            sha256_hex(&default),
            "cd6675243d7aa6b4b3062af7baeeddc6cd9f82d149eecdb46e46c2a9262c9f60"
        );
        let org = invoke_tool_path(json!({"target": "example.com", "org_name": "acme"})).await;
        assert_eq!(
            sha256_hex(&org),
            "a6316bf9406f715738a2e45e4900a4e4319313deaf3e4d217dc928d403200b2c"
        );
        if let Some(dir) = std::env::var_os("GITHUB_DORK_COMPARE_DIR") {
            let dir = std::path::PathBuf::from(dir);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("graph_default.json"), default).unwrap();
            std::fs::write(dir.join("graph_org.json"), org).unwrap();
        }
    }

    #[test]
    fn emit_compare_dumps() {
        let Some(dir) = std::env::var_os("GITHUB_DORK_COMPARE_DIR") else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cases = [
            ("example.com", ""),
            ("*.Example.COM", ""),
            ("  Example.COM  ", ""),
            ("\texample.com\n", ""),
            ("example.com", "acme"),
            ("*.Example.COM", "acme"),
            ("example.com", "ACME"),
            ("example.com", "   "),
            ("예시.한국", ""),
            ("", ""),
            ("   ", ""),
            ("*.", ""),
            ("*", ""),
            ("*.*.example.com", ""),
            ("ex ample.com", ""),
            ("*.foo.bar", ""),
            ("example.com", "acme/evil"),
            ("ex\"ample.com", ""),
        ];
        for (index, (target, org_name)) in cases.iter().enumerate() {
            let dump = github_dork_target(target, org_name);
            std::fs::write(dir.join(format!("{index:02}.json")), dump).unwrap();
        }
        let omitted = invoke(json!({"target": "example.com"}).as_object().unwrap()).unwrap();
        std::fs::write(dir.join("omitted.json"), omitted).unwrap();
        let empty_org = invoke(
            json!({"target": "example.com", "org_name": ""})
                .as_object()
                .unwrap(),
        )
        .unwrap();
        std::fs::write(dir.join("empty_org.json"), empty_org).unwrap();
        let extra = invoke(
            json!({"target": "example.com", "nope": 1})
                .as_object()
                .unwrap(),
        )
        .unwrap();
        std::fs::write(dir.join("extra.json"), extra).unwrap();
        let org = invoke(
            json!({"target": "example.com", "org_name": "acme"})
                .as_object()
                .unwrap(),
        )
        .unwrap();
        std::fs::write(dir.join("invoke_org.json"), org).unwrap();
    }
}
