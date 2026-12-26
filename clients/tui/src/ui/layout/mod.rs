//! Flexbox layout: the part of Yoga that Ink's boxes use, with the same
//! single-precision arithmetic and pixel rounding.
//!
//! Axis 0 is horizontal and axis 1 is vertical.

mod cache;
mod flex;
mod round;

use super::node::{Border, Layout, Node};
use super::style::Level;
use super::text::Content;

/// How a size limits an element.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Mode {
    Exact,
    AtMost,
    Unlimited,
}

#[derive(Clone, Copy, Debug)]
struct Space {
    size: [f32; 2],
    mode: [Mode; 2],
}

pub(super) struct Item<'a> {
    pub node: &'a Node,
    pub children: Vec<usize>,
    /// Text elements only.
    pub content: Option<Content>,
    layout: Layout,
    /// Unknown until the first pass; an explicit basis is kept from then on.
    basis: Option<f32>,
    /// Size from the latest pass, and from the latest pass that placed children.
    measured: [f32; 2],
    size: [f32; 2],
    position: [f32; 2],
    cache: cache::Cache,
}

impl Item<'_> {
    fn margin(&self, axis: usize) -> f32 {
        let layout = &self.layout;
        match axis {
            0 => layout.margin_left + layout.margin_right,
            _ => layout.margin_top + layout.margin_bottom,
        }
    }

    fn leading_margin(&self, axis: usize) -> f32 {
        [self.layout.margin_left, self.layout.margin_top][axis]
    }

    /// Padding and border before the content.
    fn leading_inset(&self, axis: usize) -> f32 {
        let border = match (self.layout.border, axis) {
            (Border::Round, _) | (Border::Top, 1) => 1.0,
            _ => 0.0,
        };
        border
            + if axis == 0 {
                self.layout.padding_x
            } else {
                0.0
            }
    }

    fn trailing_inset(&self, axis: usize) -> f32 {
        let border = match self.layout.border {
            Border::Round => 1.0,
            _ => 0.0,
        };
        border
            + if axis == 0 {
                self.layout.padding_x
            } else {
                0.0
            }
    }

    fn inset(&self, axis: usize) -> f32 {
        self.leading_inset(axis) + self.trailing_inset(axis)
    }

    fn fixed(&self, axis: usize) -> Option<f32> {
        [self.layout.width, self.layout.height][axis]
    }

    fn minimum(&self, axis: usize) -> Option<f32> {
        if axis == 1 {
            self.layout.min_height
        } else {
            None
        }
    }

    fn at_least_minimum(&self, axis: usize, value: f32) -> f32 {
        match self.minimum(axis) {
            Some(minimum) if value < minimum => minimum,
            _ => value,
        }
    }

    /// Never smaller than the minimum or the padding and border.
    fn bound(&self, axis: usize, value: f32) -> f32 {
        self.at_least_minimum(axis, value).max(self.inset(axis))
    }

    fn measured_with_margin(&self, axis: usize) -> f32 {
        self.measured[axis] + self.margin(axis)
    }

    fn basis(&self) -> f32 {
        self.basis.unwrap_or(0.0)
    }

    fn is_flexible(&self) -> bool {
        self.layout.grow != 0.0 || self.layout.shrink != 0.0
    }
}

/// A laid out tree. The root is item 0.
pub(super) struct Tree<'a> {
    pub items: Vec<Item<'a>>,
}

/// A solved element's position in its parent and its size, in whole cells.
#[derive(Clone, Copy, Debug)]
pub(super) struct Placement {
    pub position: [i32; 2],
    pub size: [i32; 2],
}

impl<'a> Tree<'a> {
    /// Solve the layout at the given width; the height follows the content.
    pub fn solve(root: &'a Node, width: Option<f32>, limit: f32, level: Level) -> Self {
        let mut tree = Self { items: Vec::new() };
        tree.add(root, None, level);
        let space = match width {
            Some(width) => Space {
                size: [width, f32::NAN],
                mode: [Mode::Exact, Mode::Unlimited],
            },
            None => {
                let free = Space {
                    size: [limit, f32::NAN],
                    mode: [Mode::AtMost, Mode::Unlimited],
                };
                tree.layout(0, free, false);
                let width = tree.items[0].measured_with_margin(0);
                Space {
                    size: [width, f32::NAN],
                    mode: [Mode::Exact, Mode::Unlimited],
                }
            }
        };
        tree.layout(0, space, true);
        tree.round(0, [0.0; 2]);
        tree
    }

    fn add(
        &mut self,
        node: &'a Node,
        background: Option<ratatui::style::Color>,
        level: Level,
    ) -> usize {
        let id = self.items.len();
        let (layout, content) = match node {
            Node::Box(node) => (node.layout.clone(), None),
            Node::Text(text) => {
                let content = Content::new(text, background, level);
                (Layout::default(), Some(content))
            }
        };
        self.items.push(Item {
            node,
            children: Vec::new(),
            content,
            layout,
            basis: None,
            measured: [0.0; 2],
            size: [0.0; 2],
            position: [0.0; 2],
            cache: cache::Cache::default(),
        });
        if let Node::Box(node) = node {
            let background = node.background.or(background);
            for child in &node.children {
                let child = self.add(child, background, level);
                self.items[id].children.push(child);
            }
        }
        id
    }

    /// Size an element, placing its children only when `place` is set.
    fn layout(&mut self, id: usize, space: Space, place: bool) {
        let item = &self.items[id];
        let margin = item
            .content
            .is_some()
            .then(|| [item.margin(0), item.margin(1)]);
        match item.cache.find(&space, place, margin) {
            Some(size) => self.items[id].measured = size,
            None => {
                self.compute(id, space, place);
                let item = &mut self.items[id];
                item.cache.store(space, place, item.measured);
            }
        }
        if place {
            let item = &mut self.items[id];
            item.size = item.measured;
        }
    }

    pub fn placement(&self, id: usize) -> Placement {
        let item = &self.items[id];
        Placement {
            position: item.position.map(|value| value as i32),
            size: item.size.map(|value| value as i32),
        }
    }
}
