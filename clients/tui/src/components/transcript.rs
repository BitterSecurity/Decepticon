//! The plain, paged transcript of the inline view.

use unicode_segmentation::UnicodeSegmentation;

use super::{dim, plain};
use crate::js;
use crate::terminal::Key;
use crate::types::AgentEvent;
use crate::ui::width::width;
use crate::ui::{BoxNode, column, row};
use crate::utils::terminal_text::strip_vt_control;

fn describe(event: &AgentEvent) -> String {
    let note = |text: &Option<String>| match text.as_deref() {
        None | Some("") => String::new(),
        Some(text) => format!(" · {text}"),
    };
    let kind = event.kind.as_str();
    let subagent = note(&event.subagent);
    let mut lines = vec![format!("[{kind}{subagent}{}]", note(&event.tool_name))];
    if let Some(args) = &event.tool_args {
        lines.push(js::stringify(&args.clone().into()));
    }
    lines.push(event.content.clone());
    let options = event.question.iter().flat_map(|question| &question.options);
    lines.extend(
        options.enumerate().map(|(index, option)| {
            format!("{}. {}: {}", index + 1, option.label, option.description)
        }),
    );
    lines.push(String::new());
    lines.join("\n")
}

/// Every event as unstyled text broken at `columns`.
pub fn transcript_lines(events: &[AgentEvent], columns: usize) -> Vec<String> {
    let limit = columns.max(2);
    let mut lines = Vec::new();
    for event in events {
        let body = strip_vt_control(&describe(event)).replace('\t', "    ");
        for raw in body.split('\n') {
            let (mut line, mut length) = (String::new(), 0);
            for grapheme in raw.graphemes(true) {
                let size = width(grapheme);
                if length + size > limit && !line.is_empty() {
                    lines.push(std::mem::take(&mut line));
                    length = 0;
                }
                line.push_str(grapheme);
                length += size;
            }
            lines.push(line);
        }
    }
    lines
}

/// Scroll position; `None` follows the newest line.
#[derive(Debug, Default)]
pub struct Pager {
    offset: Option<usize>,
}

fn page_size(rows: usize) -> usize {
    rows.saturating_sub(10).max(1)
}

impl Pager {
    fn start(&self, total: usize, rows: usize) -> (usize, usize) {
        let last = total.saturating_sub(page_size(rows));
        (self.offset.unwrap_or(last).min(last), last)
    }

    pub fn key(&mut self, key: &Key, total: usize, rows: usize) {
        let (start, last) = self.start(total, rows);
        if key.page_up {
            self.offset = Some(start.saturating_sub(page_size(rows)));
        }
        if key.page_down {
            let next = start + page_size(rows);
            self.offset = (next < last).then_some(next);
        }
    }

    pub fn node(&self, lines: &[String], rows: usize) -> BoxNode {
        let (start, _) = self.start(lines.len(), rows);
        let end = (start + page_size(rows)).min(lines.len());
        let first = if lines.is_empty() { 0 } else { start + 1 };
        let title = format!("TRANSCRIPT · {first}–{end} / {}", lines.len());
        let body = plain(lines[start..end].join("\n"));
        column()
            .child(plain(title).bold())
            .child(dim("PgUp/PgDn scroll · /commands · Esc closes"))
            .child(row().height(page_size(rows)).clip().child(body))
    }
}
