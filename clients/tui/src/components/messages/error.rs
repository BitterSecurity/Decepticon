//! Errors, with cause and recovery when a tool reported them.

use serde_json::Value;

use crate::components::{Look, dim, entry, plain, tinted};
use crate::js;
use crate::ui::BoxNode;
use crate::utils::terminal_text::terminal_text;
use crate::utils::theme::{ERROR, WARNING};

const MAX: usize = 1000;
const HEAD: usize = 600;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StructuredError {
    pub tool: String,
    pub cause: String,
    pub recovery: Option<String>,
}

/// The error envelope of the backend's tools.
pub fn parse_structured(content: &str) -> Option<StructuredError> {
    let value = js::parse(content).ok()?;
    if value.get("is_error") != Some(&Value::Bool(true)) {
        return None;
    }
    let recovery = value.get("recovery").filter(|value| js::truthy(value));
    Some(StructuredError {
        tool: value.get("tool")?.as_str()?.into(),
        cause: value.get("cause")?.as_str()?.into(),
        recovery: recovery.map(js::string),
    })
}

/// `dismissable` adds the hint; the screen handles the key.
pub fn error_message(content: &str, dismissable: bool, look: &Look) -> BoxNode {
    let content = terminal_text(content);
    let long = !look.is_transcript() && js::len(&content) > MAX;
    let shown = if long {
        let tail = js::slice_last(&content, MAX - HEAD);
        format!("{}\n...\n{tail}", js::slice(&content, 0, HEAD))
    } else {
        content
    };
    let label = plain(tinted("error> ", ERROR).bold());
    if let Some(error) = parse_structured(&shown) {
        let recovery = error
            .recovery
            .map(|text| dim(format!("  Recovery: {text}")));
        let header = label
            .span(tinted(format!("[{}] ", error.tool), WARNING).bold())
            .span(tinted(error.cause, ERROR));
        return entry()
            .child(header)
            .children(recovery)
            .children(dismissable.then(|| dim("  esc to dismiss")));
    }
    let dismiss = if long {
        "ctrl+o to expand · esc to dismiss"
    } else {
        "esc to dismiss"
    };
    entry()
        .child(label.span(tinted(shown, ERROR)))
        .children(dismissable.then(|| dim(dismiss)))
        .children(look.expand_hint().filter(|_| long))
}
