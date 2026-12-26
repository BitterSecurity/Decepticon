//! What an interrupted MCP tool call asks the client (`langgraph_api.api.mcp._elicitation`).
//!
//! The interrupts of a paused run form a [`Round`] of `elicitation/create` requests, keyed:
//! - an interrupt value `{"type": "mcp_elicitation", "requests": …}` relays the MCP requests it
//!   lists (a list of requests with a `key`, or a `{key: request}` map), form or URL mode, and
//!   resumes with `{"responses": {key: {"action", "content"?}}}`;
//! - `{"type": "tool_approval", …}` with a `response_schema` asks for one review decision checked
//!   against that schema;
//! - a HITL review (`action_requests` + `review_configs`, or the camelCase spelling) asks one form
//!   per action (decision approve / edit / reject / respond, the message, the edited arguments)
//!   and resumes with `{"decisions": [...]}`;
//! - anything else is a question answered by a form: a non-blank string with a text answer, or a
//!   value with a `response_schema`. Other values can't be asked (an error result).
//!
//! Several interrupts in one round get their keys scoped by the interrupt value; the resume value
//! is then a map by interrupt id.

use std::collections::HashMap;

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::mcp_forms::{FormSchema, Unsupported};

pub const UNASKABLE_INPUT_MESSAGE: &str = "This tool needs input that can't be asked over MCP";
const MAX_URL_LENGTH: usize = 4096;
const UNSAFE_URL: &str = "An elicitation URL needs https (or http on this machine), a host, and no credentials";
const LOOPBACK_HOSTS: [&str; 3] = ["localhost", "127.0.0.1", "::1"];
const DECISIONS: [(&str, &str); 4] = [("approve", "Approve"), ("edit", "Edit the arguments"), ("reject", "Reject"), ("respond", "Answer for the tool")];

/// Why a round can't be asked, or an answer can't be used.
#[derive(Debug, Clone, PartialEq)]
pub enum ElicitError {
    /// `UnaskableInterrupt`: the call ends with an error result.
    Unaskable(String),
    /// `InvalidAnswer`: a `-32602` error.
    InvalidAnswer(String),
}

fn unaskable<T>(m: impl Into<String>) -> Result<T, ElicitError> {
    Err(ElicitError::Unaskable(m.into()))
}

fn invalid<T>(m: impl Into<String>) -> Result<T, ElicitError> {
    Err(ElicitError::InvalidAnswer(m.into()))
}

impl From<Unsupported> for ElicitError {
    fn from(u: Unsupported) -> Self {
        ElicitError::Unaskable(u.message)
    }
}

/// `digest`: the first 16 hex digits of the SHA-256 of the parts as sorted compact JSON.
pub fn digest(parts: &[&Value]) -> String {
    let encoded = crate::jsonfmt::sorted_compact(&Value::Array(parts.iter().map(|p| (*p).clone()).collect()));
    let h = Sha256::digest(encoded.as_bytes());
    hex(&h)[..16].to_string()
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Python's `repr` of a string.
pub fn py_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if !py_printable(c) => {
                let n = c as u32;
                if n < 0x100 {
                    out.push_str(&format!("\\x{n:02x}"));
                } else if n < 0x10000 {
                    out.push_str(&format!("\\u{n:04x}"));
                } else {
                    out.push_str(&format!("\\U{n:08x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// Python's `str.isprintable` for one character (format, private-use and separator characters
/// other than the space are not printable).
pub fn py_printable(c: char) -> bool {
    if c == ' ' {
        return true;
    }
    let n = c as u32;
    let format = matches!(n, 0xAD | 0x600..=0x605 | 0x61C | 0x6DD | 0x70F | 0x890..=0x891 | 0x8E2 | 0x180E | 0x200B..=0x200F | 0x202A..=0x202E
        | 0x2060..=0x2064 | 0x2066..=0x206F | 0xFEFF | 0xFFF9..=0xFFFB | 0x110BD | 0x110CD | 0x13430..=0x1343F | 0x1BCA0..=0x1BCA3
        | 0x1D173..=0x1D17A | 0xE0001 | 0xE0020..=0xE007F);
    let private = matches!(n, 0xE000..=0xF8FF | 0xF0000..=0x10FFFF);
    !(c.is_control() || c.is_whitespace() || format || private)
}

/// Python's `str.isspace` for one character.
fn py_space(c: char) -> bool {
    c.is_whitespace() || matches!(c as u32, 0x1C..=0x1F)
}

/// `_text`: a non-blank string.
pub fn text(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str).filter(|s| !s.chars().all(py_space))
}

/// The client's answer to one request (`ElicitResult`).
#[derive(Debug, Clone, PartialEq)]
pub struct ElicitResult {
    pub action: String,
    pub content: Option<Map<String, Value>>,
}

/// One `inputResponses` entry: an elicitation result, or another kind of response (sampling,
/// roots), or `None` when it is no valid response at all (`Invalid request parameters`).
#[derive(Debug, Clone, PartialEq)]
pub enum InputResponse {
    Elicit(ElicitResult),
    Other,
}

fn is_meta(v: Option<&Value>) -> bool {
    matches!(v, None | Some(Value::Null) | Some(Value::Object(_)))
}

fn opt_str(v: Option<&Value>) -> bool {
    matches!(v, None | Some(Value::Null) | Some(Value::String(_)))
}

/// `InputResponse` validation: `CreateMessageResult | ListRootsResult | ElicitResult`, the one
/// with most known fields set (the first on a tie).
pub fn input_response(v: &Value) -> Option<InputResponse> {
    let m = v.as_object()?;
    if !is_meta(m.get("_meta")) {
        return None;
    }
    let content_ok = |c: &Value| match c {
        Value::Null => true,
        Value::Object(o) => o.values().all(|x| match x {
            Value::Array(a) => a.iter().all(Value::is_string),
            Value::Object(_) => false,
            _ => true,
        }),
        _ => false,
    };
    let elicit = m.get("action").and_then(Value::as_str).filter(|a| matches!(*a, "accept" | "decline" | "cancel")).is_some() && m.get("content").is_none_or(content_ok);
    let roots = m.get("roots").and_then(Value::as_array).is_some_and(|r| {
        r.iter().all(|x| x.as_object().is_some_and(|o| o.get("uri").is_some_and(Value::is_string) && opt_str(o.get("name")) && is_meta(o.get("_meta"))))
    });
    let sampling = m.get("model").is_some_and(Value::is_string)
        && m.get("role").and_then(Value::as_str).is_some_and(|r| matches!(r, "user" | "assistant"))
        && m.get("content").is_some_and(|c| c.is_object() || c.is_array())
        && opt_str(m.get("stopReason"));
    let set = |keys: &[&str]| keys.iter().filter(|k| m.contains_key(**k)).count();
    let mut best: Option<(usize, InputResponse)> = None;
    for (ok, n, r) in [
        (sampling, set(&["_meta", "content", "model", "role", "stopReason"]), InputResponse::Other),
        (roots, set(&["_meta", "roots"]), InputResponse::Other),
        (
            elicit,
            set(&["_meta", "action", "content"]),
            InputResponse::Elicit(ElicitResult {
                action: m.get("action").and_then(Value::as_str).unwrap_or_default().to_string(),
                content: m.get("content").and_then(Value::as_object).cloned(),
            }),
        ),
    ] {
        if ok && best.as_ref().is_none_or(|(b, _)| n > *b) {
            best = Some((n, r));
        }
    }
    best.map(|(_, r)| r)
}

/// A question in a round.
#[derive(Debug, Clone, PartialEq)]
pub enum Question {
    Form { key: String, message: String, form: FormSchema },
    Url { key: String, message: String, url: String },
}

impl Question {
    pub fn key(&self) -> &str {
        match self {
            Question::Form { key, .. } | Question::Url { key, .. } => key,
        }
    }

    pub fn mode(&self) -> &'static str {
        match self {
            Question::Form { .. } => "form",
            Question::Url { .. } => "url",
        }
    }

    fn with_key(&self, k: String) -> Question {
        let mut q = self.clone();
        match &mut q {
            Question::Form { key, .. } | Question::Url { key, .. } => *key = k,
        }
        q
    }

    /// The `elicitation/create` request.
    pub fn request(&self) -> Value {
        match self {
            Question::Form { message, form, .. } => {
                json!({"method": "elicitation/create", "params": {"mode": "form", "message": message, "requestedSchema": form.schema}})
            }
            Question::Url { message, url, .. } => json!({"method": "elicitation/create", "params": {"mode": "url", "message": message, "url": url}}),
        }
    }

    fn content(&self, r: &ElicitResult) -> Result<Map<String, Value>, ElicitError> {
        match self {
            Question::Form { form, .. } => form.parse(r.content.as_ref()).map_or_else(|| invalid("Form content does not match requestedSchema"), Ok),
            Question::Url { .. } => Ok(Map::new()),
        }
    }

    /// `FormQuestion.answer`.
    fn answer(&self, r: &ElicitResult) -> Result<Value, ElicitError> {
        let c = self.content(r)?;
        match self {
            Question::Form { form, .. } => Ok(form.value(&c)),
            Question::Url { .. } => Ok(Value::Object(c)),
        }
    }

    /// `relayed`: the response passed back to the graph.
    fn relayed(&self, r: &ElicitResult) -> Result<Value, ElicitError> {
        match self {
            Question::Form { .. } if r.action == "accept" => Ok(json!({"action": "accept", "content": self.content(r)?})),
            _ => Ok(json!({"action": r.action})),
        }
    }
}

type Results = HashMap<String, ElicitResult>;

/// `ReviewDialect`.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Dialect {
    Snake,
    Camel,
}

impl Dialect {
    fn allowed(self) -> &'static str {
        match self {
            Dialect::Snake => "allowed_decisions",
            Dialect::Camel => "allowedDecisions",
        }
    }

    fn edit(self, name: &str, args: Map<String, Value>) -> Value {
        let field = match self {
            Dialect::Snake => "edited_action",
            Dialect::Camel => "editedAction",
        };
        let mut m = Map::new();
        m.insert("type".into(), json!("edit"));
        m.insert(field.into(), json!({"name": name, "args": args}));
        Value::Object(m)
    }
}

/// `ReviewKeys`: `review-<digest>.<n>`, numbered per reviewed action.
#[derive(Default)]
struct ReviewKeys {
    asked: HashMap<String, usize>,
}

impl ReviewKeys {
    fn next(&mut self, parts: &[&Value]) -> String {
        let d = digest(parts);
        let n = self.asked.entry(d.clone()).or_insert(0);
        *n += 1;
        format!("review-{d}.{n}")
    }
}

#[derive(Debug, Clone)]
struct ReviewedAction {
    name: String,
    decisions: Vec<String>,
    question: Question,
    dialect: Dialect,
}

fn are_decisions(v: Option<&Value>) -> Option<Vec<String>> {
    let a = v?.as_array()?;
    if a.is_empty() || !a.iter().all(|d| d.as_str().is_some_and(|d| DECISIONS.iter().any(|(k, _)| *k == d))) {
        return None;
    }
    Some(a.iter().filter_map(|d| d.as_str().map(String::from)).collect())
}

impl ReviewedAction {
    fn of(request: &Value, decisions: Option<&Value>, dialect: Dialect, keys: &mut ReviewKeys) -> Result<Self, ElicitError> {
        let found = request.as_object().and_then(|r| match (r.get("name"), r.get("args")) {
            (Some(Value::String(n)), Some(Value::Object(a))) => Some((r, n.clone(), a.clone())),
            _ => None,
        });
        let (Some((rest, name, args)), Some(listed)) = (found, are_decisions(decisions)) else {
            return unaskable("A review needs a tool name, its arguments and its decisions");
        };
        let mut allowed: Vec<String> = Vec::new();
        for d in listed {
            if !allowed.contains(&d) {
                allowed.push(d);
            }
        }
        let message = text(rest.get("description")).map(String::from).unwrap_or_else(|| format!("Run {name}?"));
        let allowed_v = json!(allowed);
        let key = keys.next(&[&json!(name), &Value::Object(args.clone()), &json!(message), &allowed_v]);
        let form = review_form(&args, &allowed)?;
        Ok(ReviewedAction { name, decisions: allowed, question: Question::Form { key, message, form }, dialect })
    }

    fn refusal(&self, results: &Results) -> Option<&'static str> {
        match results[self.question.key()].action.as_str() {
            "cancel" => Some("cancel"),
            "decline" if !self.decisions.iter().any(|d| d == "reject") => Some("decline"),
            _ => None,
        }
    }

    fn decision(&self, results: &Results) -> Result<Value, ElicitError> {
        let r = &results[self.question.key()];
        if r.action == "decline" {
            return Ok(json!({"type": "reject"}));
        }
        decision(&self.name, &self.question.answer(r)?, self.dialect)
    }
}

fn review_schema(args: &Map<String, Value>, decisions: &[String]) -> Map<String, Value> {
    let choices: Vec<Value> =
        decisions.iter().map(|d| json!({"const": d, "title": DECISIONS.iter().find(|(k, _)| k == d).map(|(_, t)| *t).unwrap_or_default()})).collect();
    let mut fields = Map::new();
    fields.insert("decision".into(), json!({"type": "string", "title": "Decision", "oneOf": choices}));
    if decisions.iter().any(|d| d == "reject" || d == "respond") {
        fields.insert(
            "message".into(),
            json!({"type": "string", "title": "Message", "description": "Why you reject the call, or the answer to send in its place"}),
        );
    }
    if decisions.iter().any(|d| d == "edit") {
        fields.insert(
            "args".into(),
            json!({"type": "string", "title": "Arguments", "description": "The arguments to run the tool with, as a JSON object",
                   "default": serde_json::to_string(args).unwrap_or_default()}),
        );
    }
    json!({"type": "object", "properties": fields, "required": ["decision"]}).as_object().cloned().unwrap_or_default()
}

fn review_form(args: &Map<String, Value>, decisions: &[String]) -> Result<FormSchema, ElicitError> {
    match FormSchema::of(&review_schema(args, decisions)) {
        Err(e) if e.too_large => {
            let uneditable: Vec<String> = decisions.iter().filter(|d| *d != "edit").cloned().collect();
            if uneditable.is_empty() {
                return Err(e.into());
            }
            Ok(FormSchema::of(&review_schema(args, &uneditable))?)
        }
        other => Ok(other?),
    }
}

/// `_decision`: a review answer as the decision the middleware takes.
fn decision(name: &str, answer: &Value, dialect: Dialect) -> Result<Value, ElicitError> {
    let d = answer.get("decision").and_then(Value::as_str);
    match d {
        Some("approve") => Ok(json!({"type": "approve"})),
        Some("reject") => Ok(match text(answer.get("message")) {
            Some(reason) => json!({"type": "reject", "message": reason}),
            None => json!({"type": "reject"}),
        }),
        Some("respond") if text(answer.get("message")).is_some() => Ok(json!({"type": "respond", "message": answer["message"]})),
        Some("edit") if answer.get("args").is_some_and(Value::is_string) => {
            let args = answer["args"].as_str().unwrap_or_default();
            match serde_json::from_str::<Value>(args) {
                Ok(Value::Object(o)) => Ok(dialect.edit(name, o)),
                _ => invalid("Edited arguments must be a JSON object"),
            }
        }
        _ => invalid("A decision needs its message or its arguments"),
    }
}

/// What one interrupt asks.
#[derive(Debug, Clone)]
enum Prompt {
    Answer(Question),
    Relayed { requests: Vec<Question>, scope: String },
    Review(Vec<ReviewedAction>),
    ToolApproval { action: ReviewedAction, schema: Value },
}

impl Prompt {
    fn questions(&self) -> Vec<Question> {
        match self {
            Prompt::Answer(q) => vec![q.clone()],
            Prompt::Relayed { requests, scope } => requests.iter().map(|r| r.with_key(format!("{scope}{}", r.key()))).collect(),
            Prompt::Review(actions) => actions.iter().map(|a| a.question.clone()).collect(),
            Prompt::ToolApproval { action, .. } => vec![action.question.clone()],
        }
    }

    fn scoped(self, scope: &str) -> Prompt {
        match self {
            Prompt::Relayed { requests, .. } => Prompt::Relayed { requests, scope: format!("{scope}/") },
            other => other,
        }
    }

    fn refusal(&self, results: &Results) -> Option<&'static str> {
        match self {
            Prompt::Answer(q) => match results[q.key()].action.as_str() {
                "decline" => Some("decline"),
                "cancel" => Some("cancel"),
                _ => None,
            },
            Prompt::Relayed { .. } => None,
            Prompt::Review(actions) => actions.iter().find_map(|a| a.refusal(results)),
            Prompt::ToolApproval { action, .. } => action.refusal(results),
        }
    }

    fn resume_value(&self, results: &Results) -> Result<Value, ElicitError> {
        match self {
            Prompt::Answer(q) => q.answer(&results[q.key()]),
            Prompt::Relayed { requests, scope } => {
                let mut out = Map::new();
                for r in requests {
                    out.insert(r.key().to_string(), r.relayed(&results[&format!("{scope}{}", r.key())])?);
                }
                Ok(json!({"responses": out}))
            }
            Prompt::Review(actions) => Ok(json!({"decisions": actions.iter().map(|a| a.decision(results)).collect::<Result<Vec<_>, _>>()?})),
            Prompt::ToolApproval { action, schema } => checked_decision(schema, action.decision(results)?),
        }
    }
}

/// `DecisionSchema.checked`.
fn checked_decision(schema: &Value, decision: Value) -> Result<Value, ElicitError> {
    // a schema that does not compile checks nothing (`ANY_DECISION`)
    let Ok(v) = jsonschema::options().should_validate_formats(false).build(schema) else {
        tracing::warn!("A tool approval's response_schema does not compile, so this answer is not checked");
        return Ok(decision);
    };
    if let Err(e) = v.validate(&decision) {
        return invalid(format!("The decision does not fit the tool: {}", reason(&e)));
    }
    Ok(decision)
}

/// `_reason`: for a `oneOf`/`anyOf` failure, the first error of the first branch whose type
/// matched.
fn reason(e: &jsonschema::ValidationError) -> String {
    use jsonschema::error::ValidationErrorKind as K;
    if let K::OneOfNotValid { context } | K::AnyOf { context } = e.kind() {
        for errors in context {
            if !errors.iter().any(|x| x.instance_path().as_str() == "/type")
                && let Some(first) = errors.first()
            {
                return first.to_string();
            }
        }
    }
    e.to_string()
}

fn approval_decisions(schema: Option<&Value>) -> Value {
    let decision_type = |b: &Value| b.get("properties").and_then(|p| p.get("type")).and_then(|t| t.get("const")).filter(|c| c.is_string()).cloned().unwrap_or(Value::Null);
    if let Some(Value::Object(mapping)) = schema.and_then(|s| s.get("discriminator")).and_then(|d| d.get("mapping")) {
        return Value::Array(mapping.keys().map(|k| json!(k)).collect());
    }
    for union in ["oneOf", "anyOf"] {
        if let Some(Value::Array(branches)) = schema.and_then(|s| s.get(union)) {
            return Value::Array(branches.iter().map(decision_type).collect());
        }
    }
    json!([schema.map(decision_type).unwrap_or(Value::Null)])
}

/// `ElicitRequestParams`: a relayed request (`url` mode first on a tie).
enum Params {
    Form { message: String, schema: Map<String, Value> },
    Url { message: String, url: String },
}

fn elicit_params(request: &Value) -> Option<Params> {
    let m = request.as_object()?;
    if !is_meta(m.get("_meta")) || !is_meta(m.get("task")) {
        return None;
    }
    let message = m.get("message").and_then(Value::as_str)?.to_string();
    let mode = m.get("mode");
    let eid = m.get("elicitationId").or_else(|| m.get("elicitation_id"));
    if mode.is_none_or(|v| v == "url")
        && opt_str(eid)
        && let Some(url) = m.get("url").and_then(Value::as_str)
    {
        return Some(Params::Url { message, url: url.to_string() });
    }
    if mode.is_none_or(|v| v == "form")
        && let Some(schema) = m.get("requestedSchema").or_else(|| m.get("requested_schema")).and_then(Value::as_object)
    {
        return Some(Params::Form { message, schema: schema.clone() });
    }
    None
}

fn relayed_question(key: Option<&Value>, request: &Value) -> Result<Question, ElicitError> {
    let k = key.and_then(Value::as_str).filter(|k| !k.is_empty());
    match (k, elicit_params(request)) {
        (Some(k), Some(Params::Form { message, schema })) if text(Some(&json!(message))).is_some() => {
            Ok(Question::Form { key: k.into(), message, form: FormSchema::of(&schema)? })
        }
        (Some(k), Some(Params::Url { message, url })) if text(Some(&json!(message))).is_some() => Ok(Question::Url { key: k.into(), message, url: safe_url(&url)? }),
        _ => unaskable("An mcp_elicitation request needs a key, a message, and a form schema or a URL"),
    }
}

/// `_safe_url`: https (http on a loopback host), a host, no credentials, a valid nonzero port,
/// at most 4096 printable characters without spaces.
fn safe_url(url: &str) -> Result<String, ElicitError> {
    let unsafe_url = || ElicitError::Unaskable(UNSAFE_URL.into());
    if url.chars().count() > MAX_URL_LENGTH || url.chars().any(|c| py_space(c) || !py_printable(c)) {
        return Err(unsafe_url());
    }
    // urllib.parse.urlsplit
    let (scheme, rest) = match url.find(':') {
        Some(i) if i > 0 && url.as_bytes()[0].is_ascii_alphabetic() && url[..i].bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')) => {
            (url[..i].to_ascii_lowercase(), &url[i + 1..])
        }
        _ => (String::new(), url),
    };
    let netloc = match rest.strip_prefix("//") {
        Some(r) => &r[..r.find(['/', '?', '#']).unwrap_or(r.len())],
        None => "",
    };
    if netloc.contains('[') != netloc.contains(']') {
        return Err(unsafe_url());
    }
    let (userinfo, hostinfo) = match netloc.rfind('@') {
        Some(i) => (Some(&netloc[..i]), &netloc[i + 1..]),
        None => (None, netloc),
    };
    let (hostname, port) = match hostinfo.split_once('[') {
        Some((before, bracketed)) => {
            let (h, after) = bracketed.split_once(']').unwrap_or((bracketed, ""));
            if !before.is_empty() || (!after.is_empty() && !after.starts_with(':')) {
                return Err(unsafe_url());
            }
            let valid = if let Some(v) = h.strip_prefix('v') {
                v.split_once('.').is_some_and(|(x, rest)| !x.is_empty() && x.bytes().all(|b| b.is_ascii_hexdigit()) && !rest.is_empty())
            } else {
                h.split('%').next().unwrap_or_default().parse::<std::net::Ipv6Addr>().is_ok()
            };
            if !valid {
                return Err(unsafe_url());
            }
            (h.to_lowercase(), after.strip_prefix(':').unwrap_or(""))
        }
        None => {
            let (h, p) = hostinfo.split_once(':').unwrap_or((hostinfo, ""));
            (h.to_lowercase(), p)
        }
    };
    let port = if port.is_empty() {
        None
    } else if port.bytes().all(|b| b.is_ascii_digit()) {
        match port.parse::<u64>() {
            Ok(p) if p <= 65535 => Some(p),
            _ => return Err(unsafe_url()),
        }
    } else {
        return Err(unsafe_url());
    };
    let secure = scheme == "https" || (scheme == "http" && LOOPBACK_HOSTS.contains(&hostname.as_str()));
    if !secure || hostname.is_empty() || userinfo.is_some() || port == Some(0) {
        return Err(unsafe_url());
    }
    Ok(url.to_string())
}

/// The answer form of a plain question (`AnswerPrompt.of`).
fn answer_prompt(interrupt: &Map<String, Value>) -> Result<Prompt, ElicitError> {
    let value = interrupt.get("value").unwrap_or(&Value::Null);
    let t = text(Some(value));
    let schema = match interrupt.get("response_schema") {
        Some(Value::Object(d)) if !d.is_empty() => d.clone(),
        _ if t.is_some() => json!({"type": "string"}).as_object().cloned().unwrap_or_default(),
        _ => return unaskable("An interrupt that is not a text question needs a response_schema"),
    };
    let form = FormSchema::wrapping(&schema)?;
    let message = t.map(String::from).unwrap_or_else(|| serde_json::to_string(value).unwrap_or_default());
    let key = format!("answer-{}", digest(&[value, &Value::Object(schema)]));
    Ok(Prompt::Answer(Question::Form { key, message, form }))
}

fn prompt(interrupt: &Map<String, Value>, keys: &mut ReviewKeys) -> Result<Prompt, ElicitError> {
    let value = interrupt.get("value").unwrap_or(&Value::Null);
    if let Some(v) = value.as_object() {
        let ty = v.get("type").and_then(Value::as_str);
        if ty == Some("mcp_elicitation") {
            return match v.get("requests") {
                Some(Value::Array(listed)) if !listed.is_empty() => Ok(Prompt::Relayed {
                    requests: listed.iter().map(|r| relayed_question(r.get("key").filter(|_| r.is_object()), r)).collect::<Result<_, _>>()?,
                    scope: String::new(),
                }),
                Some(Value::Object(keyed)) if !keyed.is_empty() => Ok(Prompt::Relayed {
                    requests: keyed.iter().map(|(k, r)| relayed_question(Some(&json!(k)), r)).collect::<Result<_, _>>()?,
                    scope: String::new(),
                }),
                _ => unaskable("An mcp_elicitation interrupt needs a request"),
            };
        }
        if ty == Some("tool_approval") {
            let schema = interrupt.get("response_schema");
            let decisions = approval_decisions(schema);
            let action = ReviewedAction::of(value, Some(&decisions), Dialect::Snake, keys)?;
            return Ok(Prompt::ToolApproval { action, schema: schema.cloned().unwrap_or(Value::Null) });
        }
        for (requests_key, configs_key, dialect) in [("action_requests", "review_configs", Dialect::Snake), ("actionRequests", "reviewConfigs", Dialect::Camel)] {
            if let (Some(Value::Array(requests)), Some(Value::Array(configs))) = (v.get(requests_key), v.get(configs_key))
                && !requests.is_empty()
            {
                if requests.len() != configs.len() {
                    return unaskable("A review needs one review config per action");
                }
                let actions = requests
                    .iter()
                    .zip(configs)
                    .map(|(r, c)| ReviewedAction::of(r, c.as_object().and_then(|c| c.get(dialect.allowed())), dialect, keys))
                    .collect::<Result<_, _>>()?;
                return Ok(Prompt::Review(actions));
            }
        }
    }
    answer_prompt(interrupt)
}

/// How a round ends: resumed with a value, or ended by a refusal.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    Resume(Value),
    End(&'static str),
}

/// `Round`: the questions of the pending interrupts.
pub struct Round {
    prompts: Vec<(String, Prompt)>,
    questions: Vec<Question>,
}

impl Round {
    pub fn of(interrupts: &[Value]) -> Result<Round, ElicitError> {
        let mut keys = ReviewKeys::default();
        let mut prompts: Vec<(String, Prompt)> = Vec::new();
        for i in interrupts {
            let iid = match i.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                Some(id) => id.to_string(),
                None => return unaskable("An interrupt without an id cannot be resumed"),
            };
            let p = prompt(i.as_object().unwrap_or(&Map::new()), &mut keys)?;
            match prompts.iter_mut().find(|(k, _)| *k == iid) {
                Some(slot) => slot.1 = p,
                None => prompts.push((iid, p)),
            }
        }
        if prompts.len() > 1 {
            // `_scopes`: `<digest of the value>.<n>`
            let mut asked: HashMap<String, usize> = HashMap::new();
            let mut scopes: HashMap<String, String> = HashMap::new();
            for i in interrupts {
                let q = digest(&[i.get("value").unwrap_or(&Value::Null)]);
                let n = asked.entry(q.clone()).or_insert(0);
                *n += 1;
                scopes.insert(i.get("id").and_then(Value::as_str).unwrap_or_default().to_string(), format!("{q}.{n}"));
            }
            prompts = prompts.into_iter().map(|(id, p)| (id.clone(), p.scoped(&scopes[&id]))).collect();
        }
        let mut questions: Vec<Question> = Vec::new();
        for (_, p) in &prompts {
            for q in p.questions() {
                match questions.iter().find(|x| x.key() == q.key()) {
                    Some(existing) if *existing != q => return unaskable(format!("Two different questions use the key {}", py_repr(q.key()))),
                    Some(_) => {}
                    None => questions.push(q),
                }
            }
        }
        Ok(Round { prompts, questions })
    }

    /// `digest`: of the requests by key.
    pub fn digest(&self) -> String {
        let mut m = Map::new();
        for q in &self.questions {
            m.insert(q.key().to_string(), q.request());
        }
        digest(&[&Value::Object(m)])
    }

    pub fn modes(&self) -> Vec<&'static str> {
        let mut m: Vec<&'static str> = self.questions.iter().map(Question::mode).collect();
        m.sort_unstable();
        m.dedup();
        m
    }

    pub fn input_requests(&self) -> Value {
        let mut m = Map::new();
        for q in &self.questions {
            m.insert(q.key().to_string(), q.request());
        }
        Value::Object(m)
    }

    pub fn answered_by(&self, answers: &Map<String, Value>) -> bool {
        self.questions.iter().all(|q| answers.contains_key(q.key()))
    }

    pub fn reply(&self, answers: &Map<String, Value>) -> Result<Reply, ElicitError> {
        let mut results = Results::new();
        for q in &self.questions {
            match answers.get(q.key()).and_then(input_response) {
                Some(InputResponse::Elicit(r)) => {
                    results.insert(q.key().to_string(), r);
                }
                _ => return invalid("Expected an elicitation result"),
            }
        }
        for (_, p) in &self.prompts {
            if let Some(r) = p.refusal(&results) {
                return Ok(Reply::End(r));
            }
        }
        let mut resumed = Map::new();
        for (id, p) in &self.prompts {
            resumed.insert(id.clone(), p.resume_value(&results)?);
        }
        if resumed.len() == 1 {
            let (id, value) = resumed.into_iter().next().unwrap_or_default();
            // `Resume.single`: a map keyed by interrupt ids is wrapped
            let by_ids = value.as_object().is_some_and(|m| m.keys().all(|k| k.len() == 32 && k.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))));
            if by_ids {
                let mut m = Map::new();
                m.insert(id, value);
                return Ok(Reply::Resume(Value::Object(m)));
            }
            return Ok(Reply::Resume(value));
        }
        Ok(Reply::Resume(Value::Object(resumed)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_match_the_reference() {
        // `answer-<digest(value, schema)>` as the reference words it
        assert_eq!(digest(&[&json!("What is your name?"), &json!({"type": "string"})]), "2a002790a006d17e");
        let r = Round::of(&[json!({"id": "a".repeat(32), "value": "What is your name?"})]).unwrap();
        assert_eq!(r.input_requests().as_object().unwrap().keys().next().unwrap(), "answer-2a002790a006d17e");
    }

    #[test]
    fn urls() {
        assert!(safe_url("https://login.example/authorize?x=1").is_ok());
        assert!(safe_url("http://localhost:8080/x").is_ok());
        assert!(safe_url("http://[::1]/x").is_ok());
        for bad in ["http://evil.example/x", "https://u@h/", "https://h:0/", "https://h:x/", "https:///x", "https://h /", "ftp://h/", "https://[zz]/"] {
            assert!(safe_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn reviews() {
        let v = json!({"action_requests": [{"name": "t", "args": {"a": 1}}], "review_configs": [{"allowed_decisions": ["approve", "reject"]}]});
        let r = Round::of(&[json!({"id": "b".repeat(32), "value": v})]).unwrap();
        let key = r.questions[0].key().to_string();
        assert!(key.starts_with("review-") && key.ends_with(".1"));
        let mut a = Map::new();
        a.insert(key.clone(), json!({"action": "decline"}));
        assert_eq!(r.reply(&a).unwrap(), Reply::Resume(json!({"decisions": [{"type": "reject"}]})));
        a.insert(key, json!({"action": "accept", "content": {"decision": "reject", "message": "no"}}));
        assert_eq!(r.reply(&a).unwrap(), Reply::Resume(json!({"decisions": [{"type": "reject", "message": "no"}]})));
    }

    #[test]
    fn repr() {
        assert_eq!(py_repr("a"), "'a'");
        assert_eq!(py_repr("it's"), "\"it's\"");
    }
}
