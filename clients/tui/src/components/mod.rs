//! What the conversation looks like: each function builds an element tree.

pub mod activity;
pub mod bash_result;
pub mod event_item;
pub mod footer;
pub mod messages;
pub mod plan;
pub mod sessions;
pub mod transcript;

use ratatui::style::Color;

use crate::types::ScreenMode;
use crate::ui::{BoxNode, Span, Text, column, text};
use crate::utils::markdown;
use crate::utils::theme::{FOCUS, TEXT};

/// How components are being shown.
#[derive(Clone, Copy, Debug, Default)]
pub struct Look {
    pub screen: ScreenMode,
    /// Show command output in full.
    pub expanded: bool,
    /// Current time in milliseconds.
    pub now: i64,
    pub markdown: markdown::Options,
}

impl Look {
    fn is_transcript(&self) -> bool {
        self.screen == ScreenMode::Transcript
    }

    /// The hint after shortened content. A sub-agent's full activity is only
    /// shown in the transcript, so it never carries the hint either.
    fn expand_hint(&self) -> Option<Text> {
        (!self.is_transcript()).then(|| dim(" (ctrl+o to expand)").italic())
    }
}

pub(crate) fn plain(content: impl Into<Span>) -> Text {
    text(content).color(TEXT)
}

pub(crate) fn dim(content: impl Into<Span>) -> Text {
    plain(content).dim()
}

pub(crate) fn tinted(content: impl Into<Span>, color: Color) -> Text {
    text(content).color(color)
}

/// The usual conversation entry: lines below one blank line.
fn entry() -> BoxNode {
    column().margin_top(1)
}

/// `n thing` or `n things`.
fn count(amount: usize, noun: &str) -> String {
    format!("{amount} {noun}{}", if amount == 1 { "" } else { "s" })
}

/// The line that opens a new conversation.
pub fn banner(version: &str) -> BoxNode {
    let title = tinted("Decepticon ", FOCUS)
        .bold()
        .span(dim(format!("· {version}")));
    entry().margin_bottom(1).child(title).child(dim(
        "/help commands · /mode conversation · /status connections",
    ))
}
