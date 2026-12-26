//! Markdown with neutral typography, including fenced code.
//!
//! The text goes through the same rules as marked 15 and marked-terminal 7, so
//! both clients show the same lines.

mod emoji;
mod inline;
mod lexer;
mod list;
mod patterns;
mod quote;
mod reflow;
mod render;
mod rules;
mod support;
mod table;

pub use support::Options;

use crate::js;

/// Format Markdown for the terminal. Text that cannot be parsed is returned
/// unchanged.
pub fn render_markdown(text: &str, options: Options) -> String {
    let Ok(document) = lexer::lex(text) else {
        return text.into();
    };
    let renderer = render::Renderer {
        document: &document,
        options,
    };
    let output = renderer.blocks(&document.tokens, true);
    js::trim_end(&output).into()
}
