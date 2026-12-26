//! Server records (assistants, threads, runs) and their JSON shapes (`langgraph_sdk.schema`).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// Current time as the reference formats it (`2026-01-01T00:00:00.000001+00:00`).
pub fn now() -> String {
    quantum_agent::checkpoint::time::utc_now_iso()
}

/// A new time-ordered id (thread and run ids are UUIDv7 in the reference).
pub fn new_id() -> String {
    uuid::Uuid::now_v7().to_string()
}

/// One saved version of an assistant (`AssistantVersion`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AssistantVersion {
    pub version: i64,
    pub graph_id: String,
    pub config: Value,
    pub context: Value,
    pub metadata: Map<String, Value>,
    pub name: String,
    pub description: Option<String>,
    pub created_at: String,
}

/// An assistant: a graph with a configuration, versioned on every update (its versions are
/// stored apart from it, [`AssistantVersion`]).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Assistant {
    pub assistant_id: String,
    pub graph_id: String,
    pub config: Value,
    pub context: Value,
    pub metadata: Map<String, Value>,
    pub name: String,
    pub description: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub version: i64,
}

impl Assistant {
    pub fn to_json(&self) -> Value {
        json!({
            "assistant_id": self.assistant_id,
            "graph_id": self.graph_id,
            "config": self.config,
            "context": self.context,
            "metadata": self.metadata,
            "name": self.name,
            "created_at": self.created_at,
            "updated_at": self.updated_at,
            "version": self.version,
            "description": self.description,
        })
    }

    /// The record as its current version (created when the record was last updated).
    pub fn current_version(&self) -> AssistantVersion {
        AssistantVersion {
            version: self.version,
            graph_id: self.graph_id.clone(),
            config: self.config.clone(),
            context: self.context.clone(),
            metadata: self.metadata.clone(),
            name: self.name.clone(),
            description: self.description.clone(),
            created_at: self.updated_at.clone(),
        }
    }

    /// Make `v` the current version; the current `context` is kept, as the reference does.
    pub fn set_latest(&mut self, v: AssistantVersion) {
        self.graph_id = v.graph_id;
        self.config = v.config;
        self.metadata = v.metadata;
        self.name = v.name;
        self.description = v.description;
        self.version = v.version;
        self.updated_at = now();
    }
}

impl AssistantVersion {
    pub fn to_json(&self, assistant_id: &str) -> Value {
        json!({
            "assistant_id": assistant_id,
            "version": self.version,
            "graph_id": self.graph_id,
            "config": self.config,
            "context": self.context,
            "metadata": self.metadata,
            "created_at": self.created_at,
            "name": self.name,
            "description": self.description,
        })
    }
}

/// `ThreadStatus`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThreadStatus {
    Idle,
    Busy,
    Interrupted,
    Error,
}

impl ThreadStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            ThreadStatus::Idle => "idle",
            ThreadStatus::Busy => "busy",
            ThreadStatus::Interrupted => "interrupted",
            ThreadStatus::Error => "error",
        }
    }
}

/// A thread's time to live (`ThreadTTLConfig`): what happens `ttl_minutes` after its last
/// update.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ThreadTtl {
    /// `delete` (the thread and its checkpoints) or `keep_latest` (prune to the latest
    /// checkpoint).
    pub strategy: String,
    pub ttl_minutes: f64,
    /// When the sweeper acts (refreshed by updates and runs).
    pub expires_at: String,
}

impl ThreadTtl {
    /// `ttl` of a request (`{"strategy", "ttl"}`, as upstream's request schemas take it).
    pub fn parse(v: &Value) -> Result<Option<ThreadTtl>, String> {
        let (strategy, minutes) = match v {
            Value::Null => return Ok(None),
            Value::Object(m) => (
                m.get("strategy").and_then(Value::as_str).unwrap_or("delete").to_string(),
                m.get("ttl").and_then(Value::as_f64),
            ),
            _ => return Err("ttl must be {\"strategy\", \"ttl\"}".into()),
        };
        let minutes = minutes.ok_or("ttl requires a number of minutes")?;
        if !(minutes > 0.0 && minutes.is_finite()) {
            return Err("ttl must be a positive number of minutes".into());
        }
        if !matches!(strategy.as_str(), "delete" | "keep_latest") {
            return Err(format!("unknown ttl strategy: {strategy}"));
        }
        let mut t = ThreadTtl { strategy, ttl_minutes: minutes, expires_at: String::new() };
        t.refresh();
        Ok(Some(t))
    }

    /// Restart the countdown from now.
    pub fn refresh(&mut self) {
        let ms = (self.ttl_minutes * 60_000.0) as i64;
        self.expires_at = crate::crons::iso(chrono::Utc::now() + chrono::Duration::milliseconds(ms));
    }

    pub fn expired(&self, at: chrono::DateTime<chrono::Utc>) -> bool {
        chrono::DateTime::parse_from_rfc3339(&self.expires_at).is_ok_and(|e| e <= at)
    }
}

/// A thread: a conversation whose state lives in the checkpointer.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Thread {
    pub thread_id: String,
    pub created_at: String,
    pub updated_at: String,
    pub state_updated_at: String,
    pub metadata: Map<String, Value>,
    pub status: ThreadStatus,
    pub config: Value,
    /// The latest state values (`None` until a run or state update sets them).
    pub values: Option<Value>,
    /// `{task_id: [interrupt, …]}` and the last run's error; reported once a run finished.
    pub interrupts: Option<Value>,
    pub error: Option<Value>,
    /// Whether `error`/`interrupts` are part of the record (set after the first run).
    pub has_run_fields: bool,
    /// Expiry, if the thread was created or updated with a `ttl`.
    #[serde(default)]
    pub ttl: Option<ThreadTtl>,
    /// Whether its graph had next steps when a run's end or a state update last set its status
    /// from its state (upstream's `thread.has_next`); `None` until then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_next: Option<bool>,
}

impl Thread {
    pub fn new(thread_id: String, metadata: Map<String, Value>) -> Self {
        let t = now();
        Thread {
            thread_id,
            created_at: t.clone(),
            updated_at: t.clone(),
            state_updated_at: t,
            metadata,
            status: ThreadStatus::Idle,
            config: json!({}),
            values: None,
            interrupts: None,
            error: None,
            has_run_fields: false,
            ttl: None,
            has_next: None,
        }
    }

    /// The status upstream gives a copy of this thread: never busy (the source's runs are not the
    /// copy's); otherwise from the error and next steps last recorded, or this thread's own status
    /// before either was.
    pub fn copy_status(&self) -> ThreadStatus {
        match (self.error.is_some(), self.has_next) {
            (true, _) => ThreadStatus::Error,
            (false, Some(true)) => ThreadStatus::Interrupted,
            (false, Some(false)) => ThreadStatus::Idle,
            (false, None) if self.status == ThreadStatus::Busy => ThreadStatus::Idle,
            (false, None) => self.status,
        }
    }

    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("thread_id".into(), json!(self.thread_id));
        m.insert("created_at".into(), json!(self.created_at));
        m.insert("updated_at".into(), json!(self.updated_at));
        m.insert("state_updated_at".into(), json!(self.state_updated_at));
        m.insert("metadata".into(), Value::Object(self.metadata.clone()));
        m.insert("status".into(), json!(self.status.as_str()));
        m.insert("config".into(), self.config.clone());
        m.insert("values".into(), self.values.clone().unwrap_or(Value::Null));
        m.insert("run_priority".into(), Value::Null);
        m.insert("fairness_group".into(), Value::Null);
        if self.has_run_fields {
            m.insert("error".into(), self.error.clone().unwrap_or(Value::Null));
            m.insert("interrupts".into(), self.interrupts.clone().unwrap_or_else(|| json!({})));
        }
        Value::Object(m)
    }
}

/// `RunStatus`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunStatus {
    Pending,
    Running,
    Success,
    Error,
    Interrupted,
    Timeout,
}

impl RunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            RunStatus::Pending => "pending",
            RunStatus::Running => "running",
            RunStatus::Success => "success",
            RunStatus::Error => "error",
            RunStatus::Interrupted => "interrupted",
            RunStatus::Timeout => "timeout",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "pending" => RunStatus::Pending,
            "running" => RunStatus::Running,
            "success" => RunStatus::Success,
            "error" => RunStatus::Error,
            "interrupted" => RunStatus::Interrupted,
            "timeout" => RunStatus::Timeout,
            _ => return None,
        })
    }

    /// Still queued or executing.
    pub fn is_active(self) -> bool {
        matches!(self, RunStatus::Pending | RunStatus::Running)
    }
}

/// A run: one assistant invocation on a thread.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Run {
    pub run_id: String,
    pub thread_id: String,
    pub assistant_id: String,
    pub metadata: Map<String, Value>,
    pub status: RunStatus,
    /// The run's arguments (`input`, `command`, `config`, `context`, `stream_mode`, …).
    pub kwargs: Value,
    pub multitask_strategy: String,
    pub created_at: String,
    pub updated_at: String,
    pub cancel_reason: Option<String>,
    pub cancel_action: Option<String>,
    /// 1 for the first execution; a run drained at shutdown goes back to `pending` with the
    /// next attempt and then continues from its last checkpoint.
    #[serde(default = "first_attempt")]
    pub attempt: u32,
    /// How many earlier attempts ended in a drain (a cooperative handoff, not a failure).
    #[serde(default)]
    pub drains: u32,
    /// The next attempt continues from the run's last checkpoint (it was drained); a run
    /// retried after its server was lost starts again from its input, as the reference's.
    #[serde(default)]
    pub resume: bool,
}

fn first_attempt() -> u32 {
    1
}

impl Run {
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("run_id".into(), json!(self.run_id));
        m.insert("thread_id".into(), json!(self.thread_id));
        m.insert("assistant_id".into(), json!(self.assistant_id));
        m.insert("metadata".into(), Value::Object(self.metadata.clone()));
        m.insert("status".into(), json!(self.status.as_str()));
        m.insert("kwargs".into(), self.kwargs.clone());
        m.insert("multitask_strategy".into(), json!(self.multitask_strategy));
        m.insert("created_at".into(), json!(self.created_at));
        m.insert("updated_at".into(), json!(self.updated_at));
        m.insert("langsmith_session_name".into(), Value::Null);
        m.insert("cancel_reason".into(), json!(self.cancel_reason));
        m.insert("priority".into(), json!(0));
        if let Some(a) = &self.cancel_action {
            m.insert("cancel_action".into(), json!(a));
        }
        Value::Object(m)
    }
}

/// A scheduled run (`Cron`): `payload` is the run request it creates on `schedule`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Cron {
    pub cron_id: String,
    pub assistant_id: String,
    /// The thread its runs go to; `None` creates a thread per run.
    pub thread_id: Option<String>,
    pub user_id: String,
    pub end_time: Option<String>,
    pub schedule: String,
    pub timezone: Option<String>,
    pub payload: Map<String, Value>,
    pub next_run_date: String,
    pub metadata: Map<String, Value>,
    /// What happens to the thread of a thread-less cron's run: `delete` (default) or `keep`.
    pub on_run_completed: Option<String>,
    pub enabled: bool,
    pub created_at: String,
    pub updated_at: String,
}

impl Cron {
    pub fn to_json(&self) -> Value {
        json!({
            "cron_id": self.cron_id,
            "assistant_id": self.assistant_id,
            "thread_id": self.thread_id,
            "user_id": self.user_id,
            "end_time": self.end_time,
            "schedule": self.schedule,
            "timezone": self.timezone,
            "payload": self.payload,
            "next_run_date": self.next_run_date,
            "metadata": self.metadata,
            "on_run_completed": self.on_run_completed,
            "enabled": self.enabled,
            "created_at": self.created_at,
            "updated_at": self.updated_at,
        })
    }
}

/// `metadata @> filter` (JSONB containment): every filter key is present with an equal value
/// (objects compared recursively by containment).
pub fn contains(have: &Value, want: &Value) -> bool {
    match (have, want) {
        (Value::Object(h), Value::Object(w)) => w.iter().all(|(k, wv)| h.get(k).is_some_and(|hv| contains(hv, wv))),
        (Value::Array(h), Value::Array(w)) => w.iter().all(|wv| h.iter().any(|hv| contains(hv, wv))),
        (a, b) => json_eq(a, b),
    }
}

/// Equality with numbers compared by value (`1 == 1.0`).
pub fn json_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        _ => a == b,
    }
}

/// Keep only `fields` of each object (`select=`), in the given order.
pub fn select_fields(v: Value, fields: Option<&[String]>) -> Value {
    match (fields, v) {
        (Some(f), Value::Object(m)) => Value::Object(f.iter().filter_map(|k| m.get(k).map(|x| (k.clone(), x.clone()))).collect()),
        (_, v) => v,
    }
}
