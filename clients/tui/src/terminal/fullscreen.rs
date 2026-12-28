//! Full frames through ratatui, which writes only the cells that changed.

use std::cell::RefCell;
use std::io;
use std::rc::Rc;

use indexmap::IndexSet;
use ratatui::backend::{Backend, ClearType, WindowSize};
use ratatui::buffer::{Buffer, Cell, CellDiffOption};
use ratatui::layout::{Position, Rect, Size};
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::Widget;
use ratatui::{Terminal, TerminalOptions, Viewport};

use super::output::CLEAR_TERMINAL;
use crate::ui::{Frame, ansi::Code};

/// Color parameters: 0–7, 8–15 and `38;5;n` or `38;2;r;g;b`.
const BASIC: [Color; 16] = [
    Color::Black,
    Color::Red,
    Color::Green,
    Color::Yellow,
    Color::Blue,
    Color::Magenta,
    Color::Cyan,
    Color::Gray,
    Color::DarkGray,
    Color::LightRed,
    Color::LightGreen,
    Color::LightYellow,
    Color::LightBlue,
    Color::LightMagenta,
    Color::LightCyan,
    Color::White,
];

const MODIFIERS: [(u16, Modifier); 9] = [
    (1, Modifier::BOLD),
    (2, Modifier::DIM),
    (3, Modifier::ITALIC),
    (4, Modifier::UNDERLINED),
    (5, Modifier::SLOW_BLINK),
    (6, Modifier::RAPID_BLINK),
    (7, Modifier::REVERSED),
    (8, Modifier::HIDDEN),
    (9, Modifier::CROSSED_OUT),
];

fn color(parameters: &[u16]) -> Option<(Color, bool)> {
    let byte = |value: u16| u8::try_from(value).ok();
    let basic = |code: u16| BASIC.get(usize::from(code)).copied();
    Some(match *parameters {
        [code @ 30..=37] => (basic(code - 30)?, false),
        [code @ 40..=47] => (basic(code - 40)?, true),
        [code @ 90..=97] => (basic(code - 82)?, false),
        [code @ 100..=107] => (basic(code - 92)?, true),
        [code @ (38 | 48), 5, index] => (Color::Indexed(byte(index)?), code == 48),
        [code @ (38 | 48), 2, red, green, blue] => {
            let color = Color::Rgb(byte(red)?, byte(green)?, byte(blue)?);
            (color, code == 48)
        }
        _ => return None,
    })
}

fn color_code(color: Color, background: bool) -> Option<String> {
    let base = if background { 40 } else { 30 };
    match color {
        Color::Indexed(index) => Some(format!("{};5;{index}", base + 8)),
        Color::Rgb(red, green, blue) => Some(format!("{};2;{red};{green};{blue}", base + 8)),
        color => {
            let index = BASIC.iter().position(|basic| *basic == color)?;
            let offset = if index < 8 { base } else { base + 52 };
            Some((offset + index).to_string())
        }
    }
}

/// Link addresses. Buffer cells refer to them through the underline color, which
/// nothing else uses.
#[derive(Default)]
struct Links(IndexSet<String>);

impl Links {
    fn mark(&mut self, start: &str) -> Color {
        let (index, _) = self.0.insert_full(start.into());
        let [_, .., red, green, blue] = index.to_be_bytes();
        Color::Rgb(red, green, blue)
    }

    fn start(&self, mark: Color) -> &str {
        let Color::Rgb(red, green, blue) = mark else {
            return "";
        };
        let index = u32::from_be_bytes([0, red, green, blue]);
        self.0.get_index(index as usize).map_or("", String::as_str)
    }
}

fn style(codes: &[Code], links: &mut Links) -> Style {
    let mut style = Style::default();
    for code in codes {
        let body = code.start.strip_prefix("\x1b[");
        let Some(body) = body.and_then(|body| body.strip_suffix('m')) else {
            style = style.underline_color(links.mark(&code.start));
            continue;
        };
        let numbers: Vec<u16> = body
            .split(';')
            .filter_map(|part| part.parse().ok())
            .collect();
        let modifier = MODIFIERS.iter().find(|(number, _)| numbers == [*number]);
        style = match (modifier, color(&numbers)) {
            (Some((_, modifier)), _) => style.add_modifier(*modifier),
            (None, Some((color, true))) => style.bg(color),
            (None, Some((color, false))) => style.fg(color),
            (None, None) => style,
        };
    }
    style
}

struct FrameWidget<'a> {
    frame: &'a Frame,
    links: &'a mut Links,
}

impl Widget for FrameWidget<'_> {
    fn render(self, area: Rect, buffer: &mut Buffer) {
        for (y, row) in (area.top()..area.bottom()).zip(&self.frame.rows) {
            for (x, cell) in (area.left()..area.right()).zip(row) {
                let Some(cell) = cell else { continue };
                let target = &mut buffer[(x, y)];
                target.set_style(style(&cell.styles, self.links));
                if cell.text.is_empty() {
                    // The wide character before it covers this column.
                    target.set_diff_option(CellDiffOption::Skip);
                } else {
                    target.set_symbol(&cell.text);
                }
            }
        }
    }
}

impl Widget for &Frame {
    fn render(self, area: Rect, buffer: &mut Buffer) {
        let links = &mut Links::default();
        FrameWidget { frame: self, links }.render(area, buffer);
    }
}

/// Collects what must be written.
struct Changes {
    size: Size,
    text: String,
    links: Rc<RefCell<Links>>,
}

impl Changes {
    fn link(&self, cell: &Cell) -> String {
        self.links.borrow().start(cell.underline_color).to_owned()
    }

    fn select(&mut self, cell: &Cell) {
        self.text.push_str("\x1b[0m");
        let modifiers = MODIFIERS
            .iter()
            .filter(|(_, modifier)| cell.modifier.contains(*modifier));
        let codes = modifiers
            .map(|(code, _)| code.to_string())
            .chain(color_code(cell.fg, false))
            .chain(color_code(cell.bg, true));
        for code in codes {
            self.text.push_str(&format!("\x1b[{code}m"));
        }
    }
}

const LINK_END: &str = "\x1b]8;;\x07";

impl Backend for Changes {
    type Error = io::Error;

    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        let mut next = None;
        let mut last: Option<&Cell> = None;
        for (x, y, cell) in content {
            let look = |cell: &Cell| (cell.fg, cell.bg, cell.modifier, cell.underline_color);
            if next != Some((x, y)) {
                self.text.push_str(&format!("\x1b[{};{}H", y + 1, x + 1));
            }
            if last.map(look) != Some(look(cell)) {
                let old = last.map(|cell| self.link(cell)).unwrap_or_default();
                let new = self.link(cell);
                if old != new && !old.is_empty() {
                    self.text.push_str(LINK_END);
                }
                self.select(cell);
                if old != new {
                    self.text.push_str(&new);
                }
            }
            self.text.push_str(cell.symbol());
            next = Some((x + 1, y));
            last = Some(cell);
        }
        if let Some(cell) = last {
            if !self.link(cell).is_empty() {
                self.text.push_str(LINK_END);
            }
            self.text.push_str("\x1b[0m");
        }
        Ok(())
    }

    /// The client keeps the cursor hidden all the time.
    fn hide_cursor(&mut self) -> io::Result<()> {
        Ok(())
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        Ok(())
    }

    fn get_cursor_position(&mut self) -> io::Result<Position> {
        Ok(Position::ORIGIN)
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, _: P) -> io::Result<()> {
        Ok(())
    }

    fn clear(&mut self) -> io::Result<()> {
        self.text.push_str(CLEAR_TERMINAL);
        Ok(())
    }

    fn clear_region(&mut self, _: ClearType) -> io::Result<()> {
        self.clear()
    }

    fn size(&self) -> io::Result<Size> {
        Ok(self.size)
    }

    fn window_size(&mut self) -> io::Result<WindowSize> {
        Ok(WindowSize {
            columns_rows: self.size,
            pixels: Size::ZERO,
        })
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) struct Painter {
    terminal: Terminal<Changes>,
}

fn dimension(value: usize) -> u16 {
    u16::try_from(value).unwrap_or(u16::MAX)
}

impl Painter {
    pub fn new((columns, rows): (usize, usize)) -> io::Result<Self> {
        let size = Size::new(dimension(columns), dimension(rows));
        let changes = Changes {
            size,
            text: String::new(),
            links: Rc::default(),
        };
        let viewport = Viewport::Fixed(Rect::from((Position::ORIGIN, size)));
        let mut terminal = Terminal::with_options(changes, TerminalOptions { viewport })?;
        terminal.backend_mut().clear()?;
        Ok(Self { terminal })
    }

    pub fn size(&self) -> (usize, usize) {
        let size = self.terminal.backend().size;
        (size.width.into(), size.height.into())
    }

    /// What to write so that the terminal shows this frame.
    pub fn paint(&mut self, frame: &Frame) -> io::Result<String> {
        let links = self.terminal.backend().links.clone();
        self.terminal.draw(|target| {
            let area = target.area();
            let widget = FrameWidget {
                frame,
                links: &mut links.borrow_mut(),
            };
            widget.render(area, target.buffer_mut());
        })?;
        Ok(std::mem::take(&mut self.terminal.backend_mut().text))
    }
}

#[cfg(test)]
mod tests {
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::ui::width::width;
    use crate::ui::{Level, column, draw, text};

    fn painted(painter: &mut Painter, content: &str) -> String {
        let node = column().height(2).child(text(content));
        painter
            .paint(&draw(node, 12, Level::TrueColor))
            .expect("frame")
    }

    #[test]
    fn writes_styles_links_and_wide_characters() {
        let mut painter = Painter::new((12, 2)).expect("terminal");
        let link = "\x1b]8;;https://a.example\x07";
        let content = format!("\x1b[1m\x1b[31m한x\x1b[39m\x1b[22m {link}go{LINK_END}");
        let first = painted(&mut painter, &content);
        assert!(first.starts_with(CLEAR_TERMINAL), "{first:?}");
        assert!(
            first.contains("\x1b[1;1H\x1b[0m\x1b[1m\x1b[31m한\x1b[1;3Hx"),
            "{first:?}"
        );
        assert!(
            first.contains(&format!("\x1b[0m{link}go{LINK_END}")),
            "{first:?}"
        );
        assert_eq!(painted(&mut painter, &content), "");
        let changed = painted(&mut painter, &content.replace('한', "ab"));
        assert_eq!(changed, "\x1b[1;1H\x1b[0m\x1b[1m\x1b[31mab\x1b[0m");
    }

    #[test]
    fn keeps_every_color_and_modifier() {
        let codes = [
            "37",
            "40",
            "94",
            "107",
            "38;5;200",
            "48;2;1;2;3",
            "2",
            "7",
            "9",
        ];
        for code in codes {
            let mut painter = Painter::new((12, 2)).expect("terminal");
            let shown = painted(&mut painter, &format!("\x1b[{code}mx"));
            assert!(
                shown.contains(&format!("\x1b[0m\x1b[{code}mx")),
                "{code}: {shown:?}"
            );
        }
    }

    /// ratatui leaves out the column after a character it takes for a wide one.
    /// That only happens after these rare characters.
    #[test]
    fn agrees_with_ratatui_about_wide_characters() {
        let wide = |text: &str| unicode_width::UnicodeWidthStr::width(text) > 1;
        let characters = (' '..='\u{3ffff}').map(String::from);
        let differ: Vec<String> = characters
            .filter(|text| wide(text) && width(text) < 2)
            .collect();
        let rare = ["\u{115f}", "\u{17a4}", "\u{17d8}", "\u{16ff0}", "\u{16ff1}"];
        assert_eq!(differ, rare);
    }

    #[test]
    fn draws_on_a_test_terminal() {
        let node = column().child(text("one")).child(text("한 two"));
        let frame = draw(node, 8, Level::None);
        let mut terminal = Terminal::new(TestBackend::new(8, 2)).expect("terminal");
        let draw = |target: &mut ratatui::Frame<'_>| target.render_widget(&frame, target.area());
        terminal.draw(draw).expect("frame");
        terminal
            .backend()
            .assert_buffer_lines(["one     ", "한 two  "]);
    }
}
