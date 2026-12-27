//! Conversation messages.

pub mod diff;
pub mod diff_lines;
pub mod error;
pub mod tool_call;

use super::{Look, dim, entry, plain, tinted};
use crate::hooks::agent::PendingTool;
use crate::js;
use crate::types::Background;
use crate::ui::{BoxNode, Text, row};
use crate::utils::format::to_fixed_1;
use crate::utils::markdown::render_markdown;
use crate::utils::terminal_text::terminal_text;
use crate::utils::theme::{
    ERROR, GLYPH_DOT, GLYPH_ELLIPSIS, GLYPH_HOOK, INFO, MUTED, RAISED, SUCCESS, WARNING,
};

const HEAD: usize = 8000;
const TAIL: usize = 2000;

fn dot(color: ratatui::style::Color) -> Text {
    plain(tinted(format!("{GLYPH_DOT} "), color))
}

pub fn user(content: &str, look: &Look) -> BoxNode {
    let long = js::len(content) > HEAD + TAIL;
    let shown = if long {
        let head = js::slice(content, 0, HEAD);
        format!(
            "{head}\n{GLYPH_ELLIPSIS}\n{}",
            js::slice_last(content, TAIL)
        )
    } else {
        content.into()
    };
    let message = plain(format!(" \u{276F} {shown} ")).background(RAISED);
    let hint = look.expand_hint().filter(|_| long);
    entry()
        .margin_bottom(1)
        .child(message.bold())
        .children(hint)
}

pub fn ai(content: &str, streaming: bool, look: &Look) -> BoxNode {
    let body = render_markdown(&terminal_text(content), look.markdown);
    let mut message = plain(plain(format!("{GLYPH_DOT} "))).span(plain(body));
    if streaming {
        message = message.span(dim(" \u{258D}"));
    }
    entry().child(message)
}

pub fn system(content: &str) -> BoxNode {
    row().margin_top(1).child(dim(content))
}

pub fn question(header: &str, question: &str) -> BoxNode {
    let header = (!header.is_empty()).then(|| tinted(format!("[{header}] "), INFO).bold());
    row().margin_top(1).children(header).child(plain(question))
}

pub fn answer(answer: &str) -> BoxNode {
    row()
        .margin_top(1)
        .child(tinted(format!("› {answer}"), SUCCESS))
}

/// The hand-over to a sub-agent; its instructions only in the transcript.
pub fn delegate(agent: &str, content: &str, look: &Look) -> BoxNode {
    let header = dot(INFO)
        .span(plain("Delegate").bold())
        .span(tinted(format!(" ({agent})"), MUTED).italic());
    let detail = look.is_transcript() && !content.is_empty();
    entry()
        .child(header)
        .children(detail.then(|| dim(format!("  {GLYPH_HOOK}  {content}"))))
}

/// A finished background command with its captured output.
pub fn background(job: &Background, output: &str) -> BoxNode {
    let failed = job.exit_code.is_some_and(|code| code != 0.0);
    let given = |text: &Option<String>| text.clone().filter(|text| !text.is_empty());
    let command = given(&job.command).map(|command| format!(" \"{command}\""));
    let exit = job
        .exit_code
        .map(|code| format!(" (exit code {})", js::number(code)));
    let session = given(&job.session).map(|session| format!("session={session}"));
    let elapsed = job
        .elapsed
        .map(|elapsed| format!("{}s", to_fixed_1(elapsed)));
    let tail: Vec<String> = session.into_iter().chain(elapsed).collect();
    let suffix = if tail.is_empty() {
        String::new()
    } else {
        format!(" — {}", tail.join(" · "))
    };
    let color = if failed { ERROR } else { SUCCESS };
    let header = tinted(format!("{GLYPH_DOT} "), color)
        .span(plain("Background command").bold())
        .span(command.unwrap_or_default())
        .span(format!(" completed{}", exit.unwrap_or_default()))
        .span(dim(suffix));
    let body = (!output.is_empty()).then(|| row().margin_left(2).child(dim(output)));
    entry().child(header).children(body)
}

/// One-line preview of the arguments of a running tool.
fn describe_args(tool: &PendingTool) -> String {
    let part = |(name, value): (&String, &serde_json::Value)| match value.as_str() {
        Some(text) => format!("{name}={text}"),
        None => format!("{name}={}", js::stringify(value)),
    };
    let parts: Vec<String> = tool.args.iter().map(part).collect();
    let joined = parts
        .join(", ")
        .replace(|ch: char| ch < ' ' || ch == '\u{7f}', " ");
    if js::len(&joined) > 96 {
        format!("{}{GLYPH_ELLIPSIS}", js::slice(&joined, 0, 96))
    } else {
        joined
    }
}

pub fn pending_tool(tool: &PendingTool) -> BoxNode {
    let args = describe_args(tool);
    let mut line = dot(WARNING).span(plain(tool.name.as_str()).bold());
    if !args.is_empty() {
        line = line.span(dim(format!("({args})")));
    }
    row().margin_top(1).child(line.span(dim(" …")))
}

/// Several searches and reads in one line.
pub fn tool_group(summary: &str, look: &Look) -> BoxNode {
    let mut line = dot(SUCCESS).span(dim(summary));
    if let Some(hint) = look.expand_hint() {
        line = line.span(hint);
    }
    entry().child(line)
}
