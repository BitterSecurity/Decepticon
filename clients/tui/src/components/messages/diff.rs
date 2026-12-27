//! A file edit as a summary, or as a full diff in the transcript.

use super::diff_lines::{Change, ChangeKind, diff_lines};
use crate::components::{Look, count, dim, entry, plain, tinted};
use crate::types::Status;
use crate::ui::{BoxNode, Text};
use crate::utils::format::short_path;
use crate::utils::theme::{ERROR, GLYPH_DOT, GLYPH_HOOK, SUCCESS};

const MAX_LINES: usize = 40;

/// The arguments of an `edit_file` call.
pub struct Edit<'a> {
    pub path: &'a str,
    pub old: &'a str,
    pub new: &'a str,
}

struct Line {
    kind: ChangeKind,
    /// Line number in the edited file.
    number: usize,
    text: String,
}

fn numbered(changes: &[Change]) -> Vec<Line> {
    let mut number = 1;
    let mut lines = Vec::new();
    for change in changes {
        let text = change.text.strip_suffix('\n').unwrap_or(&change.text);
        for text in text.split('\n') {
            lines.push(Line {
                kind: change.kind,
                number,
                text: text.into(),
            });
            number += usize::from(change.kind != ChangeKind::Removed);
        }
    }
    lines
}

fn summary(lines: &[Line]) -> String {
    let total = |kind| lines.iter().filter(|line| line.kind == kind).count();
    let (added, removed) = (total(ChangeKind::Added), total(ChangeKind::Removed));
    let mut parts = Vec::new();
    if added > 0 {
        parts.push(format!("Added {}", count(added, "line")));
    }
    if removed > 0 {
        parts.push(format!("removed {}", count(removed, "line")));
    }
    if parts.is_empty() {
        "No changes".into()
    } else {
        parts.join(", ")
    }
}

fn header(edit: &Edit<'_>, failed: bool) -> Text {
    let color = if failed { ERROR } else { SUCCESS };
    plain(tinted(format!("{GLYPH_DOT} "), color))
        .span(plain("Update").bold())
        .span(dim(format!("({})", short_path(edit.path))).italic())
}

fn diff_line(line: &Line, gutter: usize) -> Text {
    let Line { kind, number, text } = line;
    let label = format!("     {number:>gutter$} ");
    let shown = match kind {
        ChangeKind::Same => plain(dim(format!("{label} {text}"))),
        ChangeKind::Added => plain(dim(label)).span(tinted(format!("+{text}"), SUCCESS)),
        ChangeKind::Removed => plain(dim(label)).span(tinted(format!("-{text}"), ERROR)),
    };
    shown.truncate()
}

pub fn diff_result(edit: &Edit<'_>, status: Option<Status>, content: &str, look: &Look) -> BoxNode {
    let failed = status == Some(Status::Error);
    let node = entry().child(header(edit, failed));
    if failed {
        let hook = plain(dim(format!("  {GLYPH_HOOK}  ")));
        return node.child(hook.span(tinted(content, ERROR)));
    }
    let lines = numbered(&diff_lines(edit.old, edit.new));
    let summary = dim(format!("  {GLYPH_HOOK}  {}", summary(&lines)));
    if !look.is_transcript() {
        let mut line = plain(summary);
        if let Some(hint) = look.expand_hint() {
            line = line.span(hint);
        }
        return node.child(line);
    }
    let last = lines.iter().map(|line| line.number).max().unwrap_or(0);
    let gutter = last.to_string().len();
    node.child(summary).children(
        lines
            .iter()
            .take(MAX_LINES)
            .map(|line| diff_line(line, gutter)),
    )
}
