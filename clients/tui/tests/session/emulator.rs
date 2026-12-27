//! A small terminal: enough to see what a user would see.

use decepticon_tui::ui::width::width;
use serde_json::{Value, json};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Debug, Default, PartialEq)]
struct Style {
    foreground: String,
    background: String,
    flags: Vec<&'static str>,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Cell {
    text: String,
    style: Style,
    /// The second column of a wide character.
    tail: bool,
}

#[derive(Clone, Debug, Default)]
struct Page {
    rows: Vec<Vec<Cell>>,
    x: usize,
    y: usize,
}

pub struct Emulator {
    columns: usize,
    rows: usize,
    page: Page,
    /// The main page while the alternate one is shown.
    main: Option<Page>,
    style: Style,
    /// Lines that scrolled off the main page.
    pub scrollback: Vec<String>,
    /// Private modes that are switched on.
    pub modes: Vec<String>,
    /// Operating system commands, such as clipboard writes.
    pub commands: Vec<String>,
    pending: Vec<u8>,
}

fn blank_page(columns: usize, rows: usize) -> Page {
    Page {
        rows: vec![vec![Cell::default(); columns]; rows],
        x: 0,
        y: 0,
    }
}

fn row_text(row: &[Cell]) -> String {
    let cells = row.iter().filter(|cell| !cell.tail);
    let text: String = cells
        .map(|cell| {
            if cell.text.is_empty() {
                " "
            } else {
                &cell.text
            }
        })
        .collect();
    text.trim_end().into()
}

/// Where the escape sequence at the start ends; `None` if input is missing.
fn sequence_length(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    match bytes.get(1)? {
        b'[' => {
            let body = &bytes[2..];
            let end = body.iter().position(|byte| (0x40..=0x7e).contains(byte))?;
            Some(end + 3)
        }
        b']' | b'P' => {
            let bell = text.find('\u{7}').map(|at| at + 1);
            let end = text[1..].find("\u{1b}\\").map(|at| at + 3);
            match (bell, end) {
                (Some(bell), Some(end)) => Some(bell.min(end)),
                (bell, end) => bell.or(end),
            }
        }
        _ => Some(2),
    }
}

impl Emulator {
    pub fn new(columns: usize, rows: usize) -> Self {
        let mut emulator = Self {
            columns,
            rows,
            page: blank_page(columns, rows),
            main: None,
            style: Style::default(),
            scrollback: Vec::new(),
            modes: Vec::new(),
            commands: Vec::new(),
            pending: Vec::new(),
        };
        // What the shell left behind.
        emulator.feed(b"$ decepticon\r\n");
        emulator
    }

    pub fn resize(&mut self, columns: usize, rows: usize) {
        for page in std::iter::once(&mut self.page).chain(self.main.as_mut()) {
            let extra = (page.y + 1).saturating_sub(rows);
            page.rows.drain(..extra);
            page.y -= extra;
            page.rows.resize(rows, Vec::new());
            for row in &mut page.rows {
                row.resize(columns, Cell::default());
            }
            page.x = page.x.min(columns - 1);
        }
        (self.columns, self.rows) = (columns, rows);
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.pending.extend_from_slice(bytes);
        let bytes = std::mem::take(&mut self.pending);
        let valid = match std::str::from_utf8(&bytes) {
            Ok(text) => text.len(),
            Err(error) => error.valid_up_to(),
        };
        let mut text = std::str::from_utf8(&bytes[..valid]).expect("valid text");
        while !text.is_empty() {
            if text.starts_with('\u{1b}') {
                let Some(length) = sequence_length(text) else {
                    break;
                };
                self.escape(&text[..length]);
                text = &text[length..];
            } else {
                let end = text.find('\u{1b}').unwrap_or(text.len());
                text[..end]
                    .graphemes(true)
                    .for_each(|glyph| self.print(glyph));
                text = &text[end..];
            }
        }
        self.pending = [text.as_bytes(), &bytes[valid..]].concat();
    }

    fn line_feed(&mut self) {
        if self.page.y + 1 < self.rows {
            self.page.y += 1;
            return;
        }
        let row = self.page.rows.remove(0);
        if self.main.is_none() {
            self.scrollback.push(row_text(&row));
        }
        self.page.rows.push(vec![Cell::default(); self.columns]);
    }

    fn print(&mut self, glyph: &str) {
        match glyph {
            // The terminal driver turns `\n` into `\r\n`, also in raw mode here:
            // Node keeps output processing on.
            "\n" => return self.line_feed(),
            "\r" => return self.page.x = 0,
            "\r\n" => {
                self.page.x = 0;
                return self.line_feed();
            }
            "\u{8}" => return self.page.x = self.page.x.saturating_sub(1),
            _ if glyph.starts_with(char::is_control) => return,
            _ => {}
        }
        let size = width(glyph).max(1);
        if self.page.x + size > self.columns {
            self.page.x = 0;
            self.line_feed();
        }
        let (x, y) = (self.page.x, self.page.y);
        for (offset, cell) in self.page.rows[y][x..x + size].iter_mut().enumerate() {
            *cell = Cell {
                text: if offset == 0 {
                    glyph.into()
                } else {
                    String::new()
                },
                style: self.style.clone(),
                tail: offset > 0,
            };
        }
        self.page.x += size;
    }

    fn escape(&mut self, sequence: &str) {
        let Some(body) = sequence.strip_prefix("\u{1b}[") else {
            self.commands.push(sequence[1..].into());
            return;
        };
        let (parameters, command) = body.split_at(body.len() - 1);
        if let Some(mode) = parameters.strip_prefix('?') {
            return self.mode(mode, command);
        }
        if parameters.starts_with(['<', '>', '=']) {
            self.commands.push(body.into());
            return;
        }
        let numbers: Vec<usize> = parameters
            .split(';')
            .map(|number| number.parse().unwrap_or(0))
            .collect();
        self.control(command, &numbers);
    }

    fn mode(&mut self, mode: &str, command: &str) {
        self.modes.retain(|known| known != mode);
        match (mode, command) {
            ("1049", "h") if self.main.is_none() => {
                let page = blank_page(self.columns, self.rows);
                self.main = Some(std::mem::replace(&mut self.page, page));
            }
            ("1049", "l") => {
                if let Some(main) = self.main.take() {
                    self.page = main;
                }
            }
            _ => {}
        }
        match command {
            "h" => self.modes.push(mode.into()),
            "l" => {}
            _ => self.commands.push(format!("?{mode}{command}")),
        }
    }

    fn control(&mut self, command: &str, numbers: &[usize]) {
        let first = numbers[0];
        let count = first.max(1);
        let (columns, rows) = (self.columns, self.rows);
        let page = &mut self.page;
        match command {
            "A" => page.y = page.y.saturating_sub(count),
            "B" => page.y = (page.y + count).min(rows - 1),
            "C" => page.x = (page.x + count).min(columns - 1),
            "D" => page.x = page.x.saturating_sub(count),
            "E" => (page.x, page.y) = (0, (page.y + count).min(rows - 1)),
            "G" => page.x = (count - 1).min(columns - 1),
            "H" => {
                let column = numbers.get(1).copied().unwrap_or(1).max(1);
                (page.x, page.y) = ((column - 1).min(columns - 1), (count - 1).min(rows - 1));
            }
            "J" => self.erase_page(first),
            "K" => self.erase_line(first),
            "m" => self.select_style(numbers),
            _ => panic!("unknown control {numbers:?}{command}"),
        }
    }

    fn erase_page(&mut self, part: usize) {
        let y = self.page.y;
        match part {
            0 => {
                self.erase_line(0);
                self.page.rows[y + 1..]
                    .iter_mut()
                    .flatten()
                    .for_each(|cell| *cell = Cell::default());
            }
            2 => self
                .page
                .rows
                .iter_mut()
                .flatten()
                .for_each(|cell| *cell = Cell::default()),
            3 => self.scrollback.clear(),
            _ => panic!("unknown erase {part}"),
        }
    }

    fn erase_line(&mut self, part: usize) {
        let x = self.page.x.min(self.columns);
        let row = &mut self.page.rows[self.page.y];
        let cells = match part {
            0 => &mut row[x..],
            2 => &mut row[..],
            _ => panic!("unknown erase {part}"),
        };
        cells.fill(Cell::default());
    }

    fn select_style(&mut self, numbers: &[usize]) {
        let mut rest = numbers;
        while let Some((&number, tail)) = rest.split_first() {
            rest = tail;
            match number {
                0 => self.style = Style::default(),
                1 | 2 | 3 | 4 | 7 | 9 => {
                    let flag = [
                        "",
                        "bold",
                        "dim",
                        "italic",
                        "underline",
                        "",
                        "",
                        "inverse",
                        "",
                        "strike",
                    ][number];
                    self.style.flags.retain(|known| *known != flag);
                    self.style.flags.push(flag);
                    self.style.flags.sort_unstable();
                }
                22 => self
                    .style
                    .flags
                    .retain(|flag| !matches!(*flag, "bold" | "dim")),
                23 => self.style.flags.retain(|flag| *flag != "italic"),
                24 => self.style.flags.retain(|flag| *flag != "underline"),
                27 => self.style.flags.retain(|flag| *flag != "inverse"),
                29 => self.style.flags.retain(|flag| *flag != "strike"),
                39 => self.style.foreground.clear(),
                49 => self.style.background.clear(),
                38 | 48 => {
                    let color = if rest[0] == 2 { 4 } else { 2 };
                    let name = rest[1..color]
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(",");
                    rest = &rest[color..];
                    if number == 38 {
                        self.style.foreground = name;
                    } else {
                        self.style.background = name;
                    }
                }
                59 => {}
                _ => panic!("unknown style {number}"),
            }
        }
    }

    pub fn is_alternate(&self) -> bool {
        self.main.is_some()
    }

    /// The shown lines without trailing blanks.
    pub fn lines(&self) -> Vec<String> {
        let mut lines: Vec<String> = self.page.rows.iter().map(|row| row_text(row)).collect();
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        lines
    }

    pub fn text(&self) -> String {
        self.lines().join("\n")
    }

    /// Lines as `[text, style, …]`, where unstyled blanks at the end are left out.
    pub fn styled(&self) -> Value {
        let row = |row: &Vec<Cell>| {
            let mut runs: Vec<(String, &Style)> = Vec::new();
            for cell in row.iter().filter(|cell| !cell.tail) {
                let text = if cell.text.is_empty() {
                    " "
                } else {
                    &cell.text
                };
                match runs.last_mut() {
                    Some((run, style)) if **style == cell.style => run.push_str(text),
                    _ => runs.push((text.into(), &cell.style)),
                }
            }
            if let Some((text, style)) = runs.last_mut()
                && **style == Style::default()
            {
                text.truncate(text.trim_end().len());
            }
            let runs = runs.iter().filter(|(text, _)| !text.is_empty());
            let runs = runs.flat_map(|(text, style)| {
                let Style {
                    foreground,
                    background,
                    flags,
                } = style;
                [
                    json!(text),
                    json!(format!("{foreground}/{background}/{}", flags.join(" "))),
                ]
            });
            runs.collect::<Value>()
        };
        let mut rows: Vec<Value> = self.page.rows.iter().map(row).collect();
        while rows.last().is_some_and(|row| row == &json!([])) {
            rows.pop();
        }
        rows.into()
    }
}
