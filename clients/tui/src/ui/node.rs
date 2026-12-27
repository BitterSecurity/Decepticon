//! The element tree: boxes laid out with flexbox and styled text.

use std::cell::Cell;
use std::rc::Rc;

use ratatui::style::Color;

use super::style::Style;

/// Where an element ended up on the screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub fn contains(&self, x: i32, y: i32) -> bool {
        (self.x..self.x + self.width).contains(&x) && (self.y..self.y + self.height).contains(&y)
    }
}

/// A place to read an element's position from after it was drawn.
#[derive(Clone, Debug, Default)]
pub struct Slot(Rc<Cell<Option<Rect>>>);

impl Slot {
    pub fn get(&self) -> Option<Rect> {
        self.0.get()
    }

    pub fn set(&self, rect: Option<Rect>) {
        self.0.set(rect);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Border {
    #[default]
    None,
    /// A single line above the content.
    Top,
    Round,
}

/// Layout properties with the defaults of Ink's `<Box>`.
#[derive(Clone, Debug)]
pub struct Layout {
    pub column: bool,
    pub grow: f32,
    pub shrink: f32,
    pub basis: Option<f32>,
    pub wrap: bool,
    pub column_gap: f32,
    pub width: Option<f32>,
    pub height: Option<f32>,
    pub min_height: Option<f32>,
    pub margin_top: f32,
    pub margin_bottom: f32,
    pub margin_left: f32,
    pub margin_right: f32,
    pub padding_x: f32,
    pub border: Border,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            column: false,
            grow: 0.0,
            shrink: 1.0,
            basis: None,
            wrap: false,
            column_gap: 0.0,
            width: None,
            height: None,
            min_height: None,
            margin_top: 0.0,
            margin_bottom: 0.0,
            margin_left: 0.0,
            margin_right: 0.0,
            padding_x: 0.0,
            border: Border::None,
        }
    }
}

#[derive(Clone, Debug)]
pub enum Node {
    Box(BoxNode),
    Text(Text),
}

impl From<BoxNode> for Node {
    fn from(node: BoxNode) -> Self {
        Self::Box(node)
    }
}

impl From<Text> for Node {
    fn from(node: Text) -> Self {
        Self::Text(node)
    }
}

#[derive(Clone, Debug, Default)]
pub struct BoxNode {
    pub layout: Layout,
    pub children: Vec<Node>,
    pub background: Option<Color>,
    pub border_color: Option<Color>,
    /// Cut off rows outside the box.
    pub clip: bool,
    pub slot: Option<Slot>,
}

pub fn row() -> BoxNode {
    BoxNode::default()
}

pub fn column() -> BoxNode {
    let mut node = BoxNode::default();
    node.layout.column = true;
    node
}

macro_rules! layout_setters {
    ($($name:ident),*) => {
        $(pub fn $name(mut self, value: u16) -> Self {
            self.layout.$name = f32::from(value);
            self
        })*
    };
}

impl BoxNode {
    layout_setters!(
        grow,
        shrink,
        column_gap,
        margin_top,
        margin_bottom,
        margin_left,
        margin_right,
        padding_x
    );

    pub fn child(mut self, node: impl Into<Node>) -> Self {
        self.children.push(node.into());
        self
    }

    pub fn children<N: Into<Node>>(mut self, nodes: impl IntoIterator<Item = N>) -> Self {
        self.children.extend(nodes.into_iter().map(Into::into));
        self
    }

    pub fn basis(mut self, value: u16) -> Self {
        self.layout.basis = Some(f32::from(value));
        self
    }

    pub fn width(mut self, value: usize) -> Self {
        self.layout.width = Some(value as f32);
        self
    }

    pub fn height(mut self, value: usize) -> Self {
        self.layout.height = Some(value as f32);
        self
    }

    pub fn min_height(mut self, value: u16) -> Self {
        self.layout.min_height = Some(f32::from(value));
        self
    }

    pub fn wrap(mut self) -> Self {
        self.layout.wrap = true;
        self
    }

    pub fn border(mut self, border: Border, color: Color) -> Self {
        self.layout.border = border;
        self.border_color = Some(color);
        self
    }

    pub fn background(mut self, color: Color) -> Self {
        self.background = Some(color);
        self
    }

    pub fn clip(mut self) -> Self {
        self.clip = true;
        self
    }

    /// Record the position in `slot` when the box is drawn.
    pub fn slot(mut self, slot: &Slot) -> Self {
        self.slot = Some(slot.clone());
        self
    }
}

#[derive(Clone, Debug)]
pub enum Span {
    Str(String),
    Text(Text),
}

impl From<Text> for Span {
    fn from(text: Text) -> Self {
        Self::Text(text)
    }
}

impl From<&str> for Span {
    fn from(text: &str) -> Self {
        Self::Str(text.into())
    }
}

impl From<String> for Span {
    fn from(text: String) -> Self {
        Self::Str(text)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Text {
    pub spans: Vec<Span>,
    pub style: Style,
    /// Cut with an ellipsis instead of wrapping.
    pub truncate: bool,
}

pub fn text(content: impl Into<Span>) -> Text {
    Text::default().span(content)
}

macro_rules! style_setters {
    ($($name:ident),*) => {
        $(pub fn $name(mut self) -> Self {
            self.style.$name = true;
            self
        })*
    };
}

impl Text {
    style_setters!(dim, bold, italic, underline, strikethrough, inverse);

    pub fn span(mut self, content: impl Into<Span>) -> Self {
        self.spans.push(content.into());
        self
    }

    pub fn color(mut self, color: Color) -> Self {
        self.style.color = Some(color);
        self
    }

    pub fn background(mut self, color: Color) -> Self {
        self.style.background = Some(color);
        self
    }

    pub fn truncate(mut self) -> Self {
        self.truncate = true;
        self
    }

    /// Turn a style on only when `on` is true.
    pub fn when(self, on: bool, style: fn(Self) -> Self) -> Self {
        if on { style(self) } else { self }
    }
}
