//! Conversation events and questions shown by the client.

use serde_json::{Map, Value, json};

use crate::js;
use crate::streaming::StreamEvent;

pub type Args = Map<String, Value>;

/// Compact prompt view or full transcript.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScreenMode {
    #[default]
    Prompt,
    Transcript,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EventKind {
    User,
    ToolResult,
    BashResult,
    AiMessage,
    Delegate,
    #[default]
    System,
    SubagentStart,
    SubagentEnd,
    AskUserQuestion,
    AskUserAnswer,
    BackgroundComplete,
}

impl EventKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::ToolResult => "tool_result",
            Self::BashResult => "bash_result",
            Self::AiMessage => "ai_message",
            Self::Delegate => "delegate",
            Self::System => "system",
            Self::SubagentStart => "subagent_start",
            Self::SubagentEnd => "subagent_end",
            Self::AskUserQuestion => "ask_user_question",
            Self::AskUserAnswer => "ask_user_answer",
            Self::BackgroundComplete => "background_complete",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Success,
    Error,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Error => "error",
        }
    }
}

/// One choice in a question picker.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AskUserOption {
    pub label: String,
    pub description: String,
}

/// An operator question; `source_id` deduplicates re-emissions on resume.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActiveQuestion {
    pub source_id: String,
    pub question: String,
    pub header: String,
    pub options: Vec<AskUserOption>,
    pub multi_select: bool,
    pub allow_other: bool,
}

/// Payload of a finished background shell session.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Background {
    pub session: Option<String>,
    pub command: Option<String>,
    pub exit_code: Option<f64>,
    pub elapsed: Option<f64>,
}

/// One displayable entry in the activity stream.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AgentEvent {
    pub id: String,
    pub kind: EventKind,
    pub content: String,
    pub tool_name: Option<String>,
    pub tool_args: Option<Args>,
    pub status: Option<Status>,
    /// Sub-agent name if the event came from a sub-agent.
    pub subagent: Option<String>,
    /// Invocation identity; absent for legacy untagged streams.
    pub session_id: Option<String>,
    pub timestamp: i64,
    /// Answered question id (`ask_user_answer`).
    pub source_id: Option<String>,
    pub question: Option<ActiveQuestion>,
    pub background: Option<Background>,
    /// Rebuilt from a checkpoint at startup; only affects exported key order.
    pub restored: bool,
}

impl AgentEvent {
    pub fn new(kind: EventKind, content: impl Into<String>) -> Self {
        Self {
            kind,
            content: content.into(),
            ..Self::default()
        }
    }

    /// The exported JSON object, with the original's member order.
    pub fn to_json(&self) -> Value {
        let mut out = Map::new();
        if self.restored {
            out.insert("id".into(), self.id.clone().into());
            out.insert("timestamp".into(), self.timestamp.into());
        }
        out.insert("type".into(), self.kind.as_str().into());
        out.insert("content".into(), self.content.clone().into());
        self.tool_json(&mut out);
        let status = self.status.map(|status| Value::from(status.as_str()));
        let late_status = self.kind == EventKind::SubagentEnd;
        if !late_status {
            put(&mut out, "status", status.clone());
        }
        put(&mut out, "subagent", self.subagent.clone().map(Value::from));
        put(
            &mut out,
            "sessionId",
            self.session_id.clone().map(Value::from),
        );
        if late_status {
            put(&mut out, "status", status);
        }
        put(
            &mut out,
            "sourceId",
            self.source_id.clone().map(Value::from),
        );
        if let Some(question) = &self.question {
            question_json(&mut out, question);
        }
        if !self.restored {
            out.insert("id".into(), self.id.clone().into());
            out.insert("timestamp".into(), self.timestamp.into());
        }
        Value::Object(out)
    }

    fn tool_json(&self, out: &mut Args) {
        put(out, "toolName", self.tool_name.clone().map(Value::from));
        put(out, "toolArgs", self.tool_args.clone().map(Value::from));
        if let Some(background) = &self.background {
            put(out, "session", background.session.clone().map(Value::from));
            put(out, "command", background.command.clone().map(Value::from));
            out.insert(
                "exitCode".into(),
                background.exit_code.map_or(Value::Null, number),
            );
            put(out, "elapsed", background.elapsed.map(number));
        }
    }
}

fn put(out: &mut Args, name: &str, value: Option<Value>) {
    if let Some(value) = value {
        out.insert(name.into(), value);
    }
}

/// A JSON number that prints integral values without a fraction.
fn number(value: f64) -> Value {
    js::parse(&js::number(value)).unwrap_or(Value::Null)
}

fn question_json(out: &mut Args, question: &ActiveQuestion) {
    let options: Vec<Value> = question
        .options
        .iter()
        .map(|option| json!({ "label": option.label, "description": option.description }))
        .collect();
    out.insert("sourceId".into(), question.source_id.clone().into());
    out.insert("question".into(), question.question.clone().into());
    out.insert("header".into(), question.header.clone().into());
    out.insert("options".into(), options.into());
    out.insert("multiSelect".into(), question.multi_select.into());
    out.insert("allowOther".into(), question.allow_other.into());
}

impl StreamEvent for AgentEvent {
    fn id(&self) -> &str {
        &self.id
    }

    fn kind(&self) -> &str {
        self.kind.as_str()
    }

    fn content(&self) -> &str {
        &self.content
    }

    fn subagent(&self) -> Option<&str> {
        self.subagent.as_deref()
    }

    fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    fn timestamp(&self) -> i64 {
        self.timestamp
    }

    fn failed(&self) -> bool {
        self.status == Some(Status::Error)
    }
}
