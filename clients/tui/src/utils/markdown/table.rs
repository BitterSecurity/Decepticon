//! Tables with borders, as cli-table3 draws them.

use super::patterns::TEXT;

const BORDER: &str = "\x1b[90m";
const HEAD: &str = "\x1b[31m";
const END: &str = "\x1b[39m";
const SIDE: &str = "│";

/// A place in the table's grid.
#[derive(Clone, Copy, Debug)]
enum Slot<'a> {
    Text(&'a str),
    /// The top left corner of a gap left by short rows.
    /// It is this many columns wide.
    Gap(usize),
    /// Covered by the gap to the left.
    Right,
    /// Covered by the gap above, which starts at this row.
    Below(usize),
}

/// What part of a row is drawn.
#[derive(Clone, Copy)]
enum Line {
    Top,
    Text,
    Bottom,
}

fn is_full_width(ch: char) -> bool {
    matches!(
        u32::from(ch),
        0x1100..=0x115f
            | 0x2329
            | 0x232a
            | 0x2e80..=0x303e
            | 0x3040..=0x3247
            | 0x3250..=0x4dbf
            | 0x4e00..=0xa4c6
            | 0xa960..=0xa97c
            | 0xac00..=0xd7a3
            | 0xf900..=0xfaff
            | 0xfe10..=0xfe19
            | 0xfe30..=0xfe6b
            | 0xff01..=0xff60
            | 0xffe0..=0xffe6
            | 0x1b000..=0x1b001
            | 0x1f200..=0x1f251
            | 0x20000..=0x3fffd
    )
}

/// Columns by the rules of string-width 4.
fn width(text: &str) -> usize {
    let text = TEXT.cell_style.remove(text);
    let text = TEXT.cell_escape.remove(&text);
    let text = TEXT.cell_emoji.replace(&text, "  ");
    let columns = |ch: char| match u32::from(ch) {
        0..=0x1f | 0x7f..=0x9f | 0x300..=0x36f => 0,
        _ if is_full_width(ch) => 2,
        _ => 1,
    };
    text.chars().map(columns).sum()
}

/// Codes that a cell leaves open are closed at its end.
fn close_styles(line: &str) -> String {
    let mut flags: Vec<(&str, bool)> = Vec::new();
    let (mut foreground, mut background) = (None, None);
    for code in TEXT.cell_style.all(line) {
        let body = &code[2..code.len() - 1];
        let first = body.split(';').next().unwrap_or_default();
        let number = if body.is_empty() {
            0
        } else {
            first.parse().unwrap_or(u32::MAX)
        };
        match number {
            30..=39 | 90..=97 => foreground = Some(code),
            40..=49 | 100..=107 => background = Some(code),
            0 => {
                flags.clear();
                (foreground, background) = (None, None);
            }
            _ => set_flag(&mut flags, code),
        }
    }
    let mut output = line.to_owned();
    for (off, _) in flags.iter().filter(|(_, on)| *on) {
        output.push_str(off);
    }
    if background.is_some_and(|code| code != "\x1b[49m") {
        output.push_str("\x1b[49m");
    }
    if foreground.is_some_and(|code| code != END) {
        output.push_str(END);
    }
    output
}

fn set_flag(flags: &mut Vec<(&str, bool)>, code: &str) {
    let (off, on) = match code {
        "\x1b[1m" => ("\x1b[22m", true),
        "\x1b[3m" => ("\x1b[23m", true),
        "\x1b[4m" => ("\x1b[24m", true),
        "\x1b[7m" => ("\x1b[27m", true),
        "\x1b[9m" => ("\x1b[29m", true),
        "\x1b[22m" => ("\x1b[22m", false),
        "\x1b[23m" => ("\x1b[23m", false),
        "\x1b[24m" => ("\x1b[24m", false),
        "\x1b[27m" => ("\x1b[27m", false),
        "\x1b[29m" => ("\x1b[29m", false),
        _ => return,
    };
    match flags.iter_mut().find(|(name, _)| *name == off) {
        Some(flag) => flag.1 = on,
        None => flags.push((off, on)),
    }
}

struct Grid<'a> {
    slots: Vec<Vec<Slot<'a>>>,
    widths: Vec<usize>,
    colors: bool,
    header: bool,
}

/// Fill the places after short rows with gaps as large as possible.
fn fill<'a>(rows: &'a [Vec<String>], columns: usize) -> Vec<Vec<Slot<'a>>> {
    let mut slots: Vec<Vec<Option<Slot<'a>>>> = rows
        .iter()
        .map(|row| {
            let mut row: Vec<_> = row.iter().map(|text| Some(Slot::Text(text))).collect();
            row.resize(columns, None);
            row
        })
        .collect();
    for y in 0..slots.len() {
        let Some(x) = slots[y].iter().position(Option::is_none) else {
            continue;
        };
        let count = slots[y][x..]
            .iter()
            .take_while(|slot| slot.is_none())
            .count();
        let below = slots[y + 1..]
            .iter()
            .take_while(|row| row[x..x + count].iter().all(Option::is_none))
            .count();
        for row in &mut slots[y..=y + below] {
            row[x..x + count].fill(Some(Slot::Right));
            row[x] = Some(Slot::Below(y));
        }
        slots[y][x] = Some(Slot::Gap(count));
    }
    let full = |row: Vec<Option<Slot<'a>>>| row.into_iter().flatten().collect();
    slots.into_iter().map(full).collect()
}

/// Draw rows of cells. The first row can be a header.
pub fn draw(rows: &[Vec<String>], header: bool, colors: bool) -> String {
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let widest = |x: usize| {
        let cells = rows.iter().filter_map(|row| row.get(x));
        cells.map(|cell| width(cell) + 2).max().unwrap_or(2)
    };
    let grid = Grid {
        slots: fill(rows, columns),
        widths: (0..columns).map(widest).collect(),
        colors,
        header,
    };
    let mut lines = Vec::new();
    for y in 0..rows.len() {
        lines.push(grid.line(y, Line::Top));
        lines.push(grid.line(y, Line::Text));
    }
    if let Some(last) = rows.len().checked_sub(1) {
        lines.push(grid.line(last, Line::Bottom));
    }
    lines.retain(|line| !line.is_empty());
    lines.join("\n")
}

impl Grid<'_> {
    fn line(&self, y: usize, line: Line) -> String {
        (0..self.widths.len())
            .map(|x| self.slot(x, y, line))
            .collect()
    }

    fn color(&self, open: &str, text: &str) -> String {
        if !self.colors || text.is_empty() {
            return text.into();
        }
        format!("{open}{}{END}", text.replace(END, open))
    }

    fn slot(&self, x: usize, y: usize, line: Line) -> String {
        let slot = self.slots[y][x];
        let columns = match slot {
            Slot::Text(_) => 1,
            Slot::Gap(columns) => columns,
            Slot::Right => return String::new(),
            Slot::Below(start) => return self.below(x, y, start, line),
        };
        match (line, slot) {
            (Line::Top, _) => self.top(x, y, columns),
            (Line::Bottom, _) => self.bottom(x, columns),
            (Line::Text, Slot::Text(text)) => {
                let text = close_styles(text);
                let space = self.widths[x].saturating_sub(2 + width(&text));
                let content = format!(" {text}{} ", " ".repeat(space));
                self.content(x, y, 1, SIDE, &content)
            }
            (Line::Text, _) => self.empty(x, y, columns, SIDE),
        }
    }

    /// The continuation of a gap that starts at row `start`.
    fn below(&self, x: usize, y: usize, start: usize, line: Line) -> String {
        let Slot::Gap(columns) = self.slots[start][x] else {
            return String::new();
        };
        match line {
            Line::Bottom => self.bottom(x, columns),
            Line::Top if x > 0 && !self.follows_gap(x, y) => self.empty(x, start, columns, "┤"),
            Line::Text | Line::Top => self.empty(x, start, columns, SIDE),
        }
    }

    fn is_last(&self, x: usize, columns: usize) -> bool {
        x + columns == self.widths.len()
    }

    fn span(&self, x: usize, columns: usize) -> usize {
        self.widths[x..x + columns].iter().sum::<usize>() + columns - 1
    }

    fn empty(&self, x: usize, y: usize, columns: usize, left: &str) -> String {
        let content = " ".repeat(self.span(x, columns));
        self.content(x, y, columns, left, &content)
    }

    fn content(&self, x: usize, y: usize, columns: usize, left: &str, content: &str) -> String {
        let right = if self.is_last(x, columns) { SIDE } else { "" };
        let content = if y == 0 && self.header {
            self.color(HEAD, content)
        } else {
            content.into()
        };
        self.color(BORDER, left) + &content + &self.color(BORDER, right)
    }

    fn top(&self, x: usize, y: usize, columns: usize) -> String {
        let mut content = String::new();
        for offset in 0..columns {
            content.push_str(self.corner(x, y, offset));
            content.push_str(&"─".repeat(self.widths[x + offset]));
        }
        if self.is_last(x, columns) {
            content.push_str(if y == 0 { "┐" } else { "┤" });
        }
        self.color(BORDER, &content)
    }

    fn corner(&self, x: usize, y: usize, offset: usize) -> &'static str {
        let above = y.checked_sub(1).map(|y| self.slots[y][x + offset]);
        let first = offset == 0;
        match above {
            None if x + offset == 0 => "┌",
            None if first => "┬",
            None => "─",
            Some(_) if x + offset == 0 => "├",
            Some(_) if first && self.follows_gap(x, y) => "├",
            Some(Slot::Right) if first => "┬",
            Some(Slot::Right) => "─",
            Some(_) if first => "┼",
            Some(_) => "┴",
        }
    }

    /// Whether the place to the left continues a gap from above.
    fn follows_gap(&self, x: usize, y: usize) -> bool {
        let left = self.slots[y][..x].iter().rev();
        let covering = left
            .skip_while(|slot| matches!(slot, Slot::Right))
            .copied()
            .next();
        matches!(covering, Some(Slot::Below(_)))
    }

    fn bottom(&self, x: usize, columns: usize) -> String {
        let left = if x == 0 { "└" } else { "┴" };
        let right = if self.is_last(x, columns) { "┘" } else { "" };
        let line = "─".repeat(self.span(x, columns));
        self.color(BORDER, &format!("{left}{line}{right}"))
    }
}
