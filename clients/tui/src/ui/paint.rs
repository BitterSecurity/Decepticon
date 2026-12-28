//! Draws a laid out tree into a grid of styled cells.

use super::ansi::{self, Code};
use super::layout::{Placement, Tree};
use super::node::{Border, BoxNode, Node, Rect};
use super::style::{Level, Style};
use super::width::width;

/// One column. A wide character is followed by empty cells.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cell {
    pub text: String,
    pub styles: Vec<Code>,
}

/// A drawn frame. Content that overflows to the right leaves `None` for columns
/// that nothing was written to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Frame {
    pub width: usize,
    pub rows: Vec<Vec<Option<Cell>>>,
}

impl Frame {
    fn new(width: usize, height: usize) -> Self {
        let blank = Cell {
            text: " ".into(),
            styles: Vec::new(),
        };
        Self {
            width,
            rows: vec![vec![Some(blank); width]; height],
        }
    }

    /// The frame's lines with escape codes, without trailing blanks.
    pub fn lines(&self) -> Vec<String> {
        let line = |row: &Vec<Option<Cell>>| {
            let cells = row
                .iter()
                .flatten()
                .map(|cell| (cell.text.as_str(), cell.styles.as_slice()));
            crate::js::trim_end(&ansi::join(cells)).to_owned()
        };
        self.rows.iter().map(line).collect()
    }

    fn put(&mut self, x: i32, y: i32, line: &str) {
        let Some(row) = usize::try_from(y).ok().and_then(|y| self.rows.get_mut(y)) else {
            return;
        };
        let Ok(mut x) = usize::try_from(x) else {
            return;
        };
        for glyph in ansi::glyphs(line) {
            let columns = width(&glyph.text).max(1);
            let blank = Cell {
                text: String::new(),
                styles: glyph.styles.clone(),
            };
            if row.len() < x + columns {
                row.resize(x + columns, None);
            }
            row[x] = Some(Cell {
                text: glyph.text,
                styles: glyph.styles,
            });
            row[x + 1..x + columns].fill(Some(blank));
            x += columns;
        }
    }
}

struct Painter<'a> {
    tree: &'a Tree<'a>,
    frame: Frame,
    level: Level,
}

/// Rows that may be drawn, end exclusive.
type Clip = Option<(i32, i32)>;

pub(super) fn paint(tree: &Tree<'_>, level: Level) -> Frame {
    let size = tree.placement(0).size;
    let dimension = |value: i32| usize::try_from(value).unwrap_or(0);
    let mut painter = Painter {
        tree,
        frame: Frame::new(dimension(size[0]), dimension(size[1])),
        level,
    };
    painter.element(0, [0, 0], None);
    painter.frame
}

impl Painter<'_> {
    fn write(&mut self, x: i32, y: i32, lines: &[String], clip: Clip) {
        for (y, line) in (y..).zip(lines) {
            if clip.is_none_or(|(top, bottom)| (top..bottom).contains(&y)) {
                self.frame.put(x, y, line);
            }
        }
    }

    fn element(&mut self, id: usize, origin: [i32; 2], clip: Clip) {
        let Placement { position, size } = self.tree.placement(id);
        let [x, y] = [origin[0] + position[0], origin[1] + position[1]];
        let item = &self.tree.items[id];
        if let Some(content) = &item.content {
            return self.write(x, y, &content.lines(size[0]), clip);
        }
        let Node::Box(node) = item.node else {
            return;
        };
        let rect = Rect {
            x,
            y,
            width: size[0],
            height: size[1],
        };
        if let Some(slot) = &node.slot {
            slot.set(Some(rect));
        }
        self.background(node, rect, clip);
        self.border(node, rect, clip);
        let clip = if node.clip {
            let edge = i32::from(node.layout.border != Border::None);
            let bottom = i32::from(node.layout.border == Border::Round);
            Some((y + edge, y + rect.height - bottom))
        } else {
            clip
        };
        for &child in &item.children {
            self.element(child, [x, y], clip);
        }
    }

    fn background(&mut self, node: &BoxNode, rect: Rect, clip: Clip) {
        let Some(color) = node.background else {
            return;
        };
        let (side, top) = match node.layout.border {
            Border::None => (0, 0),
            Border::Top => (0, 1),
            Border::Round => (1, 2),
        };
        let (Ok(width), Ok(height)) = (
            usize::try_from(rect.width - 2 * side),
            usize::try_from(rect.height - top),
        ) else {
            return;
        };
        let style = Style {
            background: Some(color),
            ..Style::default()
        };
        let line = style.paint(" ".repeat(width), self.level);
        self.write(
            rect.x + side,
            rect.y + top.min(1),
            &vec![line; height],
            clip,
        );
    }

    fn border(&mut self, node: &BoxNode, rect: Rect, clip: Clip) {
        let level = self.level;
        let style = Style {
            color: node.border_color,
            ..Style::default()
        };
        let paint = |text: String| vec![style.paint(text, level)];
        let across = |sides: i32| "─".repeat(usize::try_from(rect.width - sides).unwrap_or(0));
        match node.layout.border {
            Border::None => {}
            Border::Top => self.write(rect.x, rect.y, &paint(across(0)), clip),
            Border::Round => {
                let height = usize::try_from(rect.height - 2).unwrap_or(0);
                let side = vec![style.paint("│".into(), level); height];
                let end = rect.x + rect.width - 1;
                let line = across(2);
                self.write(rect.x, rect.y, &paint(format!("╭{line}╮")), clip);
                self.write(rect.x, rect.y + 1, &side, clip);
                self.write(end, rect.y + 1, &side, clip);
                let bottom = rect.y + rect.height - 1;
                self.write(rect.x, bottom, &paint(format!("╰{line}╯")), clip);
            }
        }
    }
}
