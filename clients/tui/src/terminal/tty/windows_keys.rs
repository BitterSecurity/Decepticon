//! The sequences Node reports for console keys.

use crossterm::event::{KeyCode, KeyModifiers};

/// `ESC [ letter` or `ESC [ number ~`, with a parameter for held keys.
fn special(code: KeyCode) -> Option<(u8, char)> {
    Some(match code {
        KeyCode::Up => (1, 'A'),
        KeyCode::Down => (1, 'B'),
        KeyCode::Right => (1, 'C'),
        KeyCode::Left => (1, 'D'),
        KeyCode::Home => (1, '~'),
        KeyCode::Insert => (2, '~'),
        KeyCode::Delete => (3, '~'),
        KeyCode::End => (4, '~'),
        KeyCode::PageUp => (5, '~'),
        KeyCode::PageDown => (6, '~'),
        _ => return None,
    })
}

fn character(code: KeyCode, control: bool) -> Option<char> {
    Some(match code {
        KeyCode::Char(ch) if control => match ch.to_ascii_lowercase() {
            letter @ 'a'..='z' => char::from(letter as u8 - b'a' + 1),
            ' ' | '@' | '2' => '\0',
            '[' => '\x1b',
            '\\' => '\x1c',
            ']' => '\x1d',
            '^' | '6' => '\x1e',
            '_' | '-' | '/' => '\x1f',
            _ => ch,
        },
        KeyCode::Char(ch) => ch,
        KeyCode::Enter if control => '\n',
        KeyCode::Enter => '\r',
        KeyCode::Tab => '\t',
        KeyCode::Esc => '\x1b',
        KeyCode::Backspace if control => '\x7f',
        KeyCode::Backspace => '\x08',
        _ => return None,
    })
}

/// Empty for keys that send nothing.
pub fn sequence(code: KeyCode, held: KeyModifiers) -> String {
    let (shift, control) = (
        held.contains(KeyModifiers::SHIFT),
        held.contains(KeyModifiers::CONTROL),
    );
    // AltGr arrives as Control and Alt but types a character.
    let typed = matches!(code, KeyCode::Char(ch) if !ch.is_ascii_alphanumeric());
    let alt_gr = typed && control && held.contains(KeyModifiers::ALT);
    let alt = held.contains(KeyModifiers::ALT) && !alt_gr;
    let prefix = if alt { "\x1b" } else { "" };
    if code == KeyCode::BackTab {
        return format!("{prefix}\x1b[Z");
    }
    if let Some((number, last)) = special(code) {
        let modifier = 1 + u8::from(shift) + 4 * u8::from(control);
        return match (last, modifier) {
            ('~', 1) => format!("{prefix}\x1b[{number}~"),
            (_, 1) => format!("{prefix}\x1b[{last}"),
            _ => format!("{prefix}\x1b[{number};{modifier}{last}"),
        };
    }
    character(code, control && !alt_gr).map_or_else(String::new, |ch| format!("{prefix}{ch}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_the_sequences_of_a_terminal() {
        let none = KeyModifiers::NONE;
        let alt_gr = KeyModifiers::CONTROL | KeyModifiers::ALT;
        for (code, held, expected) in [
            (KeyCode::Char('é'), none, "é"),
            (KeyCode::Char('c'), KeyModifiers::CONTROL, "\x03"),
            (KeyCode::Char('_'), KeyModifiers::CONTROL, "\x1f"),
            (KeyCode::Char('p'), KeyModifiers::ALT, "\x1bp"),
            (KeyCode::Char('@'), alt_gr, "@"),
            (KeyCode::Enter, none, "\r"),
            (KeyCode::Enter, KeyModifiers::ALT, "\x1b\r"),
            (KeyCode::Backspace, none, "\x08"),
            (KeyCode::Up, none, "\x1b[A"),
            (KeyCode::Left, KeyModifiers::CONTROL, "\x1b[1;5D"),
            (KeyCode::Delete, none, "\x1b[3~"),
            (KeyCode::End, KeyModifiers::CONTROL, "\x1b[4;5~"),
            (KeyCode::BackTab, KeyModifiers::SHIFT, "\x1b[Z"),
            (KeyCode::F(5), none, ""),
        ] {
            assert_eq!(sequence(code, held), expected, "{code:?} {held:?}");
        }
    }
}
