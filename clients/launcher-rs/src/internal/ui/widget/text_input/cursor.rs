//! The blinking block cursor of a text field.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::internal::ui::ansi::Color;
use crate::internal::ui::style::Style;
use crate::internal::ui::tea::{Cmd, Msg};

const BLINK_INTERVAL: Duration = Duration::from_millis(530);

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug)]
pub struct Cursor {
    id: u64,
    tag: u64,
    focused: bool,
    hidden: bool,
    style: Style,
}

impl Cursor {
    pub fn new(color: Option<Color>) -> Self {
        Cursor {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            tag: 0,
            focused: false,
            hidden: true,
            style: Style::new().foreground_color(color),
        }
    }

    pub fn restyle(&mut self, color: Option<Color>) {
        self.style = Style::new().foreground_color(color);
        self.hidden = !self.focused;
    }

    pub fn focus(&mut self) -> Cmd {
        self.focused = true;
        self.show()
    }

    pub fn blur(&mut self) {
        self.focused = false;
        self.hidden = true;
    }

    /// Shows the cursor and starts a new blink interval.
    pub fn show(&mut self) -> Cmd {
        self.hidden = false;
        self.schedule()
    }

    fn schedule(&mut self) -> Cmd {
        self.tag += 1;
        let (id, tag) = (self.id, self.tag);
        Cmd::After(BLINK_INTERVAL, Msg::Blink { id, tag })
    }

    pub fn update(&mut self, msg: &Msg) -> Cmd {
        match msg {
            Msg::Focus => self.focus(),
            Msg::Blur => {
                self.blur();
                Cmd::None
            }
            Msg::Blink { id, tag } if self.focused && (*id, *tag) == (self.id, self.tag) => {
                self.hidden = !self.hidden;
                self.schedule()
            }
            _ => Cmd::None,
        }
    }

    /// Shows the character under the cursor, in `plain` style while the cursor
    /// is blinked off.
    pub fn view(&self, under: &str, plain: &Style) -> String {
        if self.hidden {
            return plain.clone().inline(true).render(under);
        }
        self.style.clone().inline(true).reverse(true).render(under)
    }
}
