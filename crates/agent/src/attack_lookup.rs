//! Offline, pinned Enterprise ATT&CK lookup for the three authoring roles.

use std::sync::LazyLock;

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use serde_json::{Value, json};

const SOURCE: &str = include_str!("../assets/mitre_lookup_19_1.json");
static INDEX: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(SOURCE).expect("bundled ATT&CK lookup index"));

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Technique,
    Tactic,
    Group,
}

impl Kind {
    fn metadata(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Technique => (
                "mitre_lookup_technique",
                "technique_id",
                "Validate an ATT&CK technique ID (Txxxx or Txxxx.xxx) against pinned Enterprise STIX.",
            ),
            Self::Tactic => (
                "mitre_lookup_tactic",
                "tactic_id",
                "Validate an ATT&CK tactic ID (TAxxxx) against pinned Enterprise STIX.",
            ),
            Self::Group => (
                "mitre_lookup_group",
                "group_id",
                "Validate an ATT&CK group ID (Gxxxx) against pinned Enterprise STIX.",
            ),
        }
    }

    fn accepts(self, identifier: &str) -> bool {
        match self {
            Self::Technique => identifier.starts_with('T') && !identifier.starts_with("TA"),
            Self::Tactic => identifier.starts_with("TA"),
            Self::Group => identifier.starts_with('G'),
        }
    }
}

fn python_repr(value: &str) -> String {
    let quote = if value.contains('\'') && !value.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut result = String::with_capacity(value.len() + 2);
    result.push(quote);
    for character in value.chars() {
        match character {
            '\\' => result.push_str("\\\\"),
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            '\t' => result.push_str("\\t"),
            value if value == quote => {
                result.push('\\');
                result.push(value);
            }
            value => result.push(value),
        }
    }
    result.push(quote);
    result
}

pub fn lookup(kind: Kind, identifier: &str) -> Value {
    let normalized = identifier.trim().to_uppercase();
    if kind.accepts(&normalized)
        && let Some(entry) = INDEX["entries"].get(&normalized)
    {
        return entry.clone();
    }
    json!({"error":format!("unknown ATT&CK ID {}", python_repr(identifier))})
}

pub fn tool(kind: Kind) -> ToolRef {
    let (name, argument, description) = kind.metadata();
    let mut schema = json!({"type":"object","properties":{},"required":[argument]});
    schema["properties"][argument] = json!({"type":"string"});
    tool_fn(
        name,
        description,
        schema,
        move |args, _runtime| async move {
            let identifier = args.get(argument).and_then(Value::as_str).unwrap_or("");
            Ok::<_, Fail>(lookup(kind, identifier))
        },
    )
    .into_ref()
}

pub fn tools_for_role(role: &str) -> Vec<ToolRef> {
    if matches!(role, "decepticon" | "exploit" | "finding_reporter") {
        [Kind::Technique, Kind::Tactic, Kind::Group]
            .into_iter()
            .map(tool)
            .collect()
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use sha2::{Digest, Sha256};
    use std::sync::Arc;

    use crate::agent::{AgentBuild, build_agent};
    use quantum_agent_harness::prelude::{GenericFakeChatModel, ModelInfo, StateBackend, messages};

    #[derive(Deserialize)]
    struct Case {
        kind: String,
        identifier: String,
        expected: Value,
    }

    #[test]
    fn recorded_python_lookups_match() {
        let cases: Vec<Case> =
            serde_json::from_str(include_str!("../fixtures/mitre_lookup_cases.json"))
                .expect("Python lookup cases");
        assert_eq!(cases.len(), 17);
        for case in cases {
            let kind = match case.kind.as_str() {
                "technique" => Kind::Technique,
                "tactic" => Kind::Tactic,
                "group" => Kind::Group,
                _ => panic!("unknown case kind"),
            };
            assert_eq!(
                lookup(kind, &case.identifier),
                case.expected,
                "{}",
                case.identifier
            );
        }
    }

    #[test]
    fn bundled_index_has_verified_provenance_and_role_scope() {
        assert_eq!(INDEX["version"], "19.1");
        assert_eq!(
            INDEX["source_sha256"],
            "bdf1ce86a4e604214c5076d37ae4dcb322678afc528df8492e6fdc1b554f5da3"
        );
        assert_eq!(
            INDEX["entries"].as_object().map(serde_json::Map::len),
            Some(886)
        );
        assert_eq!(
            format!("{:x}", Sha256::digest(SOURCE.as_bytes())),
            "62657f5ce833bf91b73cfac295d0defa1750d3b49f0069653fc773136f15b7c2"
        );
        for role in ["decepticon", "exploit", "finding_reporter"] {
            let tools = tools_for_role(role);
            assert_eq!(tools.len(), 3);
            assert_eq!(tools[0].name(), "mitre_lookup_technique");
            assert_eq!(tools[1].name(), "mitre_lookup_tactic");
            assert_eq!(tools[2].name(), "mitre_lookup_group");
        }
        assert!(tools_for_role("recon").is_empty());
    }

    #[tokio::test]
    async fn coordinator_graph_uses_registered_lookup_tools() {
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[
                        messages::ToolCall::new(
                            "mitre_lookup_technique",
                            json!({"technique_id":"t1190"}),
                            "lookup-technique",
                        ),
                        messages::ToolCall::new(
                            "mitre_lookup_group",
                            json!({"group_id":"G9999"}),
                            "lookup-unknown",
                        ),
                    ],
                ),
                json!("ATT&CK lookup checked."),
                json!("ATT&CK lookup checked."),
                json!("ATT&CK lookup checked."),
                json!("ATT&CK lookup checked."),
            ])),
            role: "decepticon".into(),
            system_prompt: "Use ATT&CK only after lookup.".into(),
            backend: Arc::new(StateBackend),
            subagents: vec![],
            tools: tools_for_role("decepticon"),
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .expect("coordinator graph");
        let state = crate::search::runtime::unfinished_close::from_graph(
            graph,
            "attack-lookup",
            json!({"messages":[{"role":"user","content":"Validate ATT&CK IDs"}]}),
        )
        .await;
        let reply = |id: &str| {
            let response = state["messages"]
                .as_array()
                .expect("messages")
                .iter()
                .find(|message| message.get("tool_call_id").and_then(Value::as_str) == Some(id))
                .expect("lookup reply");
            let text = messages::content_text(response);
            let payload = text
                .lines()
                .find(|line| line.starts_with('{'))
                .expect("lookup JSON");
            serde_json::from_str::<Value>(payload).expect("lookup result")
        };
        assert_eq!(reply("lookup-technique")["id"], "T1190");
        assert_eq!(
            reply("lookup-unknown")["error"],
            "unknown ATT&CK ID 'G9999'"
        );
    }
}
