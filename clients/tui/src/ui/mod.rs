//! A small port of Ink: element trees are laid out with flexbox and drawn as
//! styled terminal rows.

pub mod ansi;
mod layout;
pub mod node;
mod paint;
pub mod style;
mod text;
mod unicode;
pub mod width;
pub mod wrap;

pub(crate) use ansi::leading_number;
pub use node::{Border, BoxNode, Node, Rect, Slot, Span, Text, column, row, text};
pub use paint::{Cell, Frame};
pub use style::{Level, Style};
pub(crate) use style::{encase, teamcity};

/// Draw a tree at the given width. The height follows the content.
pub fn draw(root: impl Into<Node>, columns: usize, level: Level) -> Frame {
    let root = Node::from(column().width(columns).child(root));
    let tree = layout::Tree::solve(&root, Some(columns as f32), columns as f32, level);
    paint::paint(&tree, level)
}

/// Draw a tree that is only as wide as its content, up to `columns`, which is
/// how Ink sizes output that stays above the live frame.
pub fn draw_static(root: impl Into<Node>, columns: usize, level: Level) -> Frame {
    let root = Node::from(column().child(root));
    let tree = layout::Tree::solve(&root, None, columns as f32, level);
    paint::paint(&tree, level)
}
