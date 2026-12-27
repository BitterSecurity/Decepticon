//! Turns terminal events into messages.

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent, MouseEventKind,
};

use super::{Key, MouseButton, Msg};

pub fn message(event: Event) -> Option<Msg> {
    match event {
        Event::Key(event) if event.kind == KeyEventKind::Release => None,
        Event::Key(event) => key(event).map(Msg::Key),
        Event::Paste(text) => Some(Msg::Paste(text)),
        Event::Mouse(event) => mouse(event),
        Event::FocusGained => Some(Msg::Focus),
        Event::FocusLost => Some(Msg::Blur),
        Event::Resize(width, height) => Some(Msg::WindowSize {
            width: i64::from(width),
            height: i64::from(height),
        }),
    }
}

fn mouse(event: MouseEvent) -> Option<Msg> {
    match event.kind {
        MouseEventKind::ScrollUp => Some(Msg::WheelUp),
        MouseEventKind::ScrollDown => Some(Msg::WheelDown),
        MouseEventKind::Down(button) => Some(Msg::Click {
            button: match button {
                crossterm::event::MouseButton::Left => MouseButton::Left,
                crossterm::event::MouseButton::Middle => MouseButton::Middle,
                crossterm::event::MouseButton::Right => MouseButton::Right,
            },
            x: i64::from(event.column),
            y: i64::from(event.row),
        }),
        _ => None,
    }
}

fn key(event: KeyEvent) -> Option<Key> {
    let mut modifiers = event.modifiers;
    let name = match event.code {
        KeyCode::Char(c) => {
            let command = KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER;
            if !modifiers.intersects(command) {
                return Some(Key::text(&c.to_string()));
            }
            match c {
                ' ' => "space".to_string(),
                c => c.to_string(),
            }
        }
        KeyCode::BackTab => {
            modifiers.insert(KeyModifiers::SHIFT);
            "tab".to_string()
        }
        KeyCode::F(number) => format!("f{number}"),
        code => named(code)?.to_string(),
    };
    let prefixes = [
        (KeyModifiers::CONTROL, "ctrl+"),
        (KeyModifiers::ALT, "alt+"),
        (KeyModifiers::SHIFT, "shift+"),
        (KeyModifiers::META, "meta+"),
        (KeyModifiers::HYPER, "hyper+"),
        (KeyModifiers::SUPER, "super+"),
    ];
    let pressed = prefixes.iter().filter(|(m, _)| modifiers.contains(*m));
    let prefix: String = pressed.map(|(_, prefix)| *prefix).collect();
    Some(Key::named(&(prefix + &name)))
}

fn named(code: KeyCode) -> Option<&'static str> {
    Some(match code {
        KeyCode::Enter => "enter",
        KeyCode::Tab => "tab",
        KeyCode::Backspace => "backspace",
        KeyCode::Esc => "esc",
        KeyCode::Up => "up",
        KeyCode::Down => "down",
        KeyCode::Left => "left",
        KeyCode::Right => "right",
        KeyCode::Home => "home",
        KeyCode::End => "end",
        KeyCode::PageUp => "pgup",
        KeyCode::PageDown => "pgdown",
        KeyCode::Delete => "delete",
        KeyCode::Insert => "insert",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_have_the_names_that_bindings_use() {
        let none = KeyModifiers::NONE;
        let cases = [
            (KeyCode::Char('a'), none, "a", "a"),
            (KeyCode::Char('A'), KeyModifiers::SHIFT, "A", "A"),
            (KeyCode::Char(' '), none, "space", " "),
            (KeyCode::Char('c'), KeyModifiers::CONTROL, "ctrl+c", ""),
            (KeyCode::Char('b'), KeyModifiers::ALT, "alt+b", ""),
            (KeyCode::BackTab, none, "shift+tab", ""),
            (KeyCode::BackTab, KeyModifiers::SHIFT, "shift+tab", ""),
            (KeyCode::Left, KeyModifiers::CONTROL, "ctrl+left", ""),
            (KeyCode::PageDown, none, "pgdown", ""),
            (KeyCode::F(5), none, "f5", ""),
        ];
        for (code, modifiers, name, text) in cases {
            let msg = message(Event::Key(KeyEvent::new(code, modifiers)));
            let Some(Msg::Key(key)) = msg else {
                panic!("no key for {code:?}");
            };
            assert_eq!((key.name(), key.text.as_str()), (name, text));
        }
        let released = KeyEvent::new_with_kind(KeyCode::Enter, none, KeyEventKind::Release);
        assert_eq!(message(Event::Key(released)), None);
    }
}
