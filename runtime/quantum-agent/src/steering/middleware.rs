//! Gives the agent the operator guidance queued in `guidance/inbox.jsonl`
//! before its next model call. As in Python, no agent installs this: queued
//! guidance is not consumed by the standard graphs.

use std::fs::OpenOptions;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use quantum_agent_harness::agents::{Fut, HookOut, Middleware};
use quantum_agent_harness::prelude::{Fail, NodeCtx, messages};
use serde_json::{Map, Value, json};

use crate::logging::{Logger, logger};
use crate::python_file::{caught, os_fail, read_text};
use crate::python_json::{dumps_ascii, loads};
use crate::python_text::splitlines;
use crate::python_tool::{now_seconds, python_error, strip, type_name};
use crate::python_value::text;

const LOG: Logger = logger("middleware.operator_steering");

pub struct OperatorSteeringMiddleware {
    guidance: Option<PathBuf>,
}

impl OperatorSteeringMiddleware {
    /// Reads the workspace of this process. Without one there is no guidance.
    pub fn from_environment() -> Self {
        let workspace = std::env::var_os("DECEPTICON_WORKSPACE_PATH");
        let workspace = workspace.filter(|workspace| !workspace.is_empty());
        Self {
            guidance: workspace.map(|workspace| Path::new(&workspace).join("guidance")),
        }
    }

    pub fn for_workspace(workspace: &Path) -> Self {
        Self {
            guidance: Some(workspace.join("guidance")),
        }
    }

    /// Reads, archives and clears the pending messages. When a line is
    /// malformed or the archive cannot be written, the inbox stays as it is.
    pub fn drain_inbox(&self) -> Result<Vec<Value>, Fail> {
        let Some(guidance) = &self.guidance else {
            return Ok(Vec::new());
        };
        let inbox = guidance.join("inbox.jsonl");
        if !inbox.exists() {
            return Ok(Vec::new());
        }
        let unread = |error: Fail| {
            let reason = caught(error, &["JSONDecodeError"])?;
            LOG.warning(&format!("failed to read operator guidance inbox: {reason}"));
            Ok(Vec::new())
        };
        let mut queued = match read_text(&inbox).and_then(|raw| parse_lines(&raw)) {
            Ok(queued) => queued,
            Err(error) => return unread(error),
        };
        if queued.is_empty() {
            return Ok(queued);
        }
        if let Err(error) = archive(&guidance.join("archive.jsonl"), &mut queued) {
            let reason = caught(error, &[])?;
            LOG.warning(&format!(
                "failed to archive operator guidance — leaving inbox intact: {reason}"
            ));
            return Ok(Vec::new());
        }
        if let Err(error) = std::fs::write(&inbox, "") {
            LOG.warning(&format!("failed to clear guidance inbox: {error}"));
        }
        LOG.info(&format!(
            "drained {} operator guidance message(s)",
            queued.len()
        ));
        Ok(queued)
    }
}

fn parse_lines(raw: &str) -> Result<Vec<Value>, Fail> {
    splitlines(strip(raw))
        .into_iter()
        .map(strip)
        .filter(|line| !line.is_empty())
        .map(|line| Ok(loads(line)?))
        .collect()
}

fn archive(path: &Path, queued: &mut [Value]) -> Result<(), Fail> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| os_fail(&error, parent))?;
    }
    let failed = |error| os_fail(&error, path);
    let file = OpenOptions::new().create(true).append(true).open(path);
    let mut file = BufWriter::new(file.map_err(failed)?);
    for message in queued {
        let kind = type_name(message);
        let Value::Object(fields) = &mut *message else {
            return Err(python_error(
                "TypeError",
                format!("'{kind}' object does not support item assignment"),
            ));
        };
        fields.insert("consumed_at".into(), json!(now_seconds()));
        writeln!(file, "{}", dumps_ascii(message)).map_err(failed)?;
    }
    file.flush().map_err(failed)
}

/// The text that the agent reads for `queued` messages.
pub fn format_guidance(queued: &[Value]) -> String {
    let mut parts = vec!["\n## 🎯 Operator Guidance (injected mid-run)\n".to_owned()];
    parts.extend(queued.iter().map(guidance_line));
    parts.push("\n---\n".into());
    parts.join("\n")
}

fn guidance_line(message: &Value) -> String {
    let field = |name: &str, default: &str| message.get(name).map_or(default.into(), text);
    let body = field("text", "");
    match message.get("kind").and_then(Value::as_str) {
        Some("reprioritize") => format!("**REPRIORITIZE**: {body}"),
        Some("exclude") => {
            format!("**NEW EXCLUSION**: {body} — do NOT touch this target/path.")
        }
        Some("credential") => format!("**CREDENTIAL PROVIDED**: {body}"),
        Some("hint") => format!("**OPERATOR HINT**: {body}"),
        Some("abort_objective") => {
            format!("**ABORT OBJECTIVE**: {body} — stop working on this immediately.")
        }
        _ => format!("**GUIDANCE** [{}]: {body}", field("priority", "normal")),
    }
}

impl Middleware for OperatorSteeringMiddleware {
    fn name(&self) -> String {
        "OperatorSteeringMiddleware".into()
    }

    fn has_before_model(&self) -> bool {
        true
    }

    fn before_model<'a>(
        &'a self,
        _state: &'a Map<String, Value>,
        _ctx: &'a NodeCtx,
    ) -> Fut<'a, Result<HookOut, Fail>> {
        Box::pin(async move {
            let queued = self.drain_inbox()?;
            if queued.is_empty() {
                return Ok(None);
            }
            let message = messages::system(&format_guidance(&queued));
            Ok(Some(vec![("messages".into(), json!([message]))]))
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use quantum_agent_harness::agents::{AgentOpts, create_quantum_agent};
    use quantum_agent_harness::prelude::GenericFakeChatModel;

    use super::*;
    use crate::python_call::recorded::{files_after, mask, write_files};
    use crate::research::recon_replay::each_unit;

    #[test]
    fn drained_guidance_matches_recorded_python_calls() {
        let units = include_str!("../../fixtures/parity-units/internals_middleware.json");
        each_unit(units, "operator_steering", |args, expected| {
            let root = tempfile::tempdir().unwrap();
            write_files(root.path(), &args[0]);
            let middleware = OperatorSteeringMiddleware::for_workspace(root.path());
            let injected = match middleware.drain_inbox() {
                Ok(queued) if queued.is_empty() => Value::Null,
                Ok(queued) => json!(format_guidance(&queued)),
                Err(error) => json!({"raises": error.kind()}),
            };
            let actual = json!({"injected": injected, "files": files_after(root.path())});
            assert_eq!(mask(&actual, "<none>"), *expected, "{}", args[0]);
        });
    }

    #[tokio::test]
    async fn a_graph_reads_the_guidance_once() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("guidance")).unwrap();
        let inbox = root.path().join("guidance/inbox.jsonl");
        std::fs::write(
            &inbox,
            "{\"kind\": \"hint\", \"text\": \"try port 8443\"}\n",
        )
        .unwrap();
        let graph = create_quantum_agent(
            Arc::new(GenericFakeChatModel::new([json!("one"), json!("two")])),
            AgentOpts {
                middleware: vec![Arc::new(OperatorSteeringMiddleware::for_workspace(
                    root.path(),
                ))],
                ..Default::default()
            },
        )
        .unwrap();
        let graph = Arc::new(graph);
        for expected in [1, 0] {
            let input = json!({"messages": [{"role": "user", "content": "go"}]});
            let result = graph.invoke(input).await.unwrap();
            let sent = result.value["messages"].as_array().unwrap();
            let hints = sent
                .iter()
                .filter(|message| messages::content_text(message).contains("try port 8443"));
            assert_eq!(hints.count(), expected);
        }
        assert_eq!(std::fs::read_to_string(inbox).unwrap(), "");
    }
}
